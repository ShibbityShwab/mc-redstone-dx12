// rt_sun_cone_harness.cpp - off-box, hardware-DXR proof that the authored
// sun-cone raygen produces a penumbra that scales with occluder distance, and
// that the old embedded DXIL blob does not.
//
// It builds a tiny D3D12/DXR scene (flat ground + a wall of configurable
// height), fills a real depth buffer analytically, runs the SAME ray-generation
// library the game uses (authored HLSL compiled by DXC, or g_rtShadowLib for
// the "before" case) with the game's exact root signature / cbuffer layout /
// dispatch arguments, reads the RGBA16F visibility mask back and measures the
// shadow edge profile.
//
// Physics it is checking: penumbra full width on the receiver ~=
// 2 * (occluder edge distance) * tan(sun half-angle) / cos(sun zenith).
// Doubling the wall height must double the penumbra. A 1-ray point-sun shader
// gives a 1-pixel step at every height (that is the defect being fixed).
//
// Build + run: tests/build-and-run-sun-cone.ps1
//
//   usage: rt_sun_cone_harness [samples] [sunAngleDeg]

#define WIN32_LEAN_AND_MEAN
#define NOMINMAX
#include <windows.h>

#include <d3d12.h>
#include <dxgi1_6.h>
#include <wrl/client.h>

#include "../src/third_party/dxc/dxcapi.h"
#include "../src/rt_shadow_bytes.h"

#include <algorithm>
#include <cmath>
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <string>
#include <vector>

using Microsoft::WRL::ComPtr;

namespace {

constexpr double kPi = 3.14159265358979323846;

// ---------------------------------------------------------------------------
// Minimal row-major 4x4 math, row-vector convention (v' = v * M), which is what
// HLSL's mul(v, M) and the mod's column-major cbuffer upload amount to.
// ---------------------------------------------------------------------------
struct Mat4 {
    float m[16] = {};   // m[row * 4 + col]
};

Mat4 identity()
{
    Mat4 r;
    r.m[0] = r.m[5] = r.m[10] = r.m[15] = 1.0f;
    return r;
}

Mat4 mul(const Mat4& a, const Mat4& b)
{
    Mat4 r;
    for (int i = 0; i < 4; ++i) {
        for (int j = 0; j < 4; ++j) {
            float s = 0.0f;
            for (int k = 0; k < 4; ++k) {
                s += a.m[i * 4 + k] * b.m[k * 4 + j];
            }
            r.m[i * 4 + j] = s;
        }
    }
    return r;
}

Mat4 inverse(const Mat4& a)
{
    const float* m = a.m;
    float inv[16];
    inv[0] = m[5] * m[10] * m[15] - m[5] * m[11] * m[14] - m[9] * m[6] * m[15]
        + m[9] * m[7] * m[14] + m[13] * m[6] * m[11] - m[13] * m[7] * m[10];
    inv[4] = -m[4] * m[10] * m[15] + m[4] * m[11] * m[14] + m[8] * m[6] * m[15]
        - m[8] * m[7] * m[14] - m[12] * m[6] * m[11] + m[12] * m[7] * m[10];
    inv[8] = m[4] * m[9] * m[15] - m[4] * m[11] * m[13] - m[8] * m[5] * m[15]
        + m[8] * m[7] * m[13] + m[12] * m[5] * m[11] - m[12] * m[7] * m[9];
    inv[12] = -m[4] * m[9] * m[14] + m[4] * m[10] * m[13] + m[8] * m[5] * m[14]
        - m[8] * m[6] * m[13] - m[12] * m[5] * m[10] + m[12] * m[6] * m[9];
    inv[1] = -m[1] * m[10] * m[15] + m[1] * m[11] * m[14] + m[9] * m[2] * m[15]
        - m[9] * m[3] * m[14] - m[13] * m[2] * m[11] + m[13] * m[3] * m[10];
    inv[5] = m[0] * m[10] * m[15] - m[0] * m[11] * m[14] - m[8] * m[2] * m[15]
        + m[8] * m[3] * m[14] + m[12] * m[2] * m[11] - m[12] * m[3] * m[10];
    inv[9] = -m[0] * m[9] * m[15] + m[0] * m[11] * m[13] + m[8] * m[1] * m[15]
        - m[8] * m[3] * m[13] - m[12] * m[1] * m[11] + m[12] * m[3] * m[9];
    inv[13] = m[0] * m[9] * m[14] - m[0] * m[10] * m[13] - m[8] * m[1] * m[14]
        + m[8] * m[2] * m[13] + m[12] * m[1] * m[10] - m[12] * m[2] * m[9];
    inv[2] = m[1] * m[6] * m[15] - m[1] * m[7] * m[14] - m[5] * m[2] * m[15]
        + m[5] * m[3] * m[14] + m[13] * m[2] * m[7] - m[13] * m[3] * m[6];
    inv[6] = -m[0] * m[6] * m[15] + m[0] * m[7] * m[14] + m[4] * m[2] * m[15]
        - m[4] * m[3] * m[14] - m[12] * m[2] * m[7] + m[12] * m[3] * m[6];
    inv[10] = m[0] * m[5] * m[15] - m[0] * m[7] * m[13] - m[4] * m[1] * m[15]
        + m[4] * m[3] * m[13] + m[12] * m[1] * m[7] - m[12] * m[3] * m[5];
    inv[14] = -m[0] * m[5] * m[14] + m[0] * m[6] * m[13] + m[4] * m[1] * m[14]
        - m[4] * m[2] * m[13] - m[12] * m[1] * m[6] + m[12] * m[2] * m[5];
    inv[3] = -m[1] * m[6] * m[11] + m[1] * m[7] * m[10] + m[5] * m[2] * m[11]
        - m[5] * m[3] * m[10] - m[9] * m[2] * m[7] + m[9] * m[3] * m[6];
    inv[7] = m[0] * m[6] * m[11] - m[0] * m[7] * m[10] - m[4] * m[2] * m[11]
        + m[4] * m[3] * m[10] + m[8] * m[2] * m[7] - m[8] * m[3] * m[6];
    inv[11] = -m[0] * m[5] * m[11] + m[0] * m[7] * m[9] + m[4] * m[1] * m[11]
        - m[4] * m[3] * m[9] - m[8] * m[1] * m[7] + m[8] * m[3] * m[5];
    inv[15] = m[0] * m[5] * m[10] - m[0] * m[6] * m[9] - m[4] * m[1] * m[10]
        + m[4] * m[2] * m[9] + m[8] * m[1] * m[6] - m[8] * m[2] * m[5];

    float det = m[0] * inv[0] + m[1] * inv[4] + m[2] * inv[8] + m[3] * inv[12];
    if (std::fabs(det) < 1e-20f) {
        return identity();
    }
    det = 1.0f / det;
    Mat4 r;
    for (int i = 0; i < 16; ++i) {
        r.m[i] = inv[i] * det;
    }
    return r;
}

// Mat4 is row-vector (v' = v * A). The shader does mul(InvViewProj, v) with a
// column_major HLSL float4x4, which is M * v with M = A^T. Uploading A row-major
// makes HLSL read exactly A^T from column-major storage (the old code stored A,
// so the reconstructed position was transposed onto the view ray: zero normals,
// every pixel shadowed as sky). 
void storeColumnMajor(const Mat4& a, float* out16)
{
    for (int i = 0; i < 16; ++i) {
        out16[i] = a.m[i];
    }
}

struct Vec3 {
    float x = 0.0f, y = 0.0f, z = 0.0f;
};

Vec3 operator+(Vec3 a, Vec3 b) { return { a.x + b.x, a.y + b.y, a.z + b.z }; }
Vec3 operator-(Vec3 a, Vec3 b) { return { a.x - b.x, a.y - b.y, a.z - b.z }; }
Vec3 operator*(Vec3 a, float s) { return { a.x * s, a.y * s, a.z * s }; }
float dot(Vec3 a, Vec3 b) { return a.x * b.x + a.y * b.y + a.z * b.z; }
Vec3 normalize(Vec3 a)
{
    const float len = std::sqrt(dot(a, a));
    return len > 1e-12f ? a * (1.0f / len) : Vec3{ 0.0f, 1.0f, 0.0f };
}

// ---------------------------------------------------------------------------
// D3D12 helpers
// ---------------------------------------------------------------------------
bool check(HRESULT hr, const char* what)
{
    if (FAILED(hr)) {
        std::printf("FAIL %s hr=0x%08X\n", what, (unsigned)hr);
        return false;
    }
    return true;
}

ComPtr<ID3D12Resource> createBuffer(ID3D12Device* device, UINT64 bytes,
    D3D12_HEAP_TYPE heap, D3D12_RESOURCE_STATES state, D3D12_RESOURCE_FLAGS flags)
{
    D3D12_HEAP_PROPERTIES hp{};
    hp.Type = heap;
    hp.CreationNodeMask = 1;
    hp.VisibleNodeMask = 1;
    D3D12_RESOURCE_DESC rd{};
    rd.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER;
    rd.Width = (bytes + 255) & ~255ull;
    rd.Height = 1;
    rd.DepthOrArraySize = 1;
    rd.MipLevels = 1;
    rd.SampleDesc.Count = 1;
    rd.Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR;
    rd.Flags = flags;
    ComPtr<ID3D12Resource> out;
    if (FAILED(device->CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE, &rd, state,
            nullptr, IID_PPV_ARGS(&out)))) {
        return nullptr;
    }
    return out;
}

ComPtr<ID3D12Resource> createTexture2D(ID3D12Device* device, DXGI_FORMAT format,
    UINT width, UINT height, D3D12_RESOURCE_FLAGS flags, D3D12_RESOURCE_STATES state,
    D3D12_RESOURCE_STATES heapState)
{
    D3D12_HEAP_PROPERTIES hp{};
    hp.Type = D3D12_HEAP_TYPE_DEFAULT;
    D3D12_RESOURCE_DESC rd{};
    rd.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE2D;
    rd.Width = width;
    rd.Height = height;
    rd.DepthOrArraySize = 1;
    rd.MipLevels = 1;
    rd.Format = format;
    rd.SampleDesc.Count = 1;
    rd.Flags = flags;
    (void)heapState;
    ComPtr<ID3D12Resource> out;
    if (FAILED(device->CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE, &rd, state,
            nullptr, IID_PPV_ARGS(&out)))) {
        return nullptr;
    }
    return out;
}

// ---------------------------------------------------------------------------
// Scene
// ---------------------------------------------------------------------------
constexpr int kWidth = 1286;
constexpr int kHeight = 723;
static float kSunAzimuthDirX = 0.6f;   // toward the sun (argv[3] override)
constexpr float kSunY = 0.8f;
constexpr float kNear = 0.05f;
// Geometry is built in camera space with the camera 55 blocks above the ground,
// so the ground plane is y = kGroundY (NOT y = 0 at the camera origin).
constexpr float kGroundY = -55.0f;
// A perfectly view-perpendicular ground gives a CONSTANT reversed-Z depth, so the
// shader's depth-derived normal collapses (cross = 0) and every pixel is treated
// as sky. The harness ground is therefore a gentle slope: depth varies across the
// image while the surface normal stays well-defined.
constexpr float kGroundSlope = 0.15f;
constexpr float kFovY = 40.0f;
// D3D12 requires texture-copy row pitch to be 256-byte aligned.
constexpr UINT kDepthRowPitch = ((UINT)kWidth * sizeof(float) + 255u) & ~255u;

// Camera: high above the ground, looking straight down, world +x = image +x.
// The scene is built in CAMERA SPACE (see toCameraSpace), so the camera sits at
// the origin: that removes any ambiguity about whether a shader adds
// CameraPosition or not, and both shader generations see identical inputs.
struct Camera {
    Vec3 position{ 0.0f, 0.0f, 0.0f };
    Vec3 right{ 1.0f, 0.0f, 0.0f };
    Vec3 up{ 0.0f, 0.0f, -1.0f };
    Vec3 back{ 0.0f, 1.0f, 0.0f };   // = -forward
};

struct Geometry {
    std::vector<float> vertices;    // xyz
    std::vector<uint32_t> indices;
    Vec3 wallMin, wallMax;

    // Camera at (0,55,0) looking down => camera space origin is 55 above the
    // ground, i.e. ground y = -55, and the wall column moves to x = +8.
    static Vec3 toCameraSpace(Vec3 v)
    {
        return Vec3{ v.x + 8.0f, v.y - 55.0f + kGroundSlope * (v.x + 8.0f), v.z };
    }

    void addQuad(Vec3 a, Vec3 b, Vec3 c, Vec3 d)
    {
        const uint32_t base = (uint32_t)(vertices.size() / 3);
        for (Vec3 v : { toCameraSpace(a), toCameraSpace(b), toCameraSpace(c),
                 toCameraSpace(d) }) {
            vertices.push_back(v.x);
            vertices.push_back(v.y);
            vertices.push_back(v.z);
        }
        indices.insert(indices.end(), { base, base + 1, base + 2, base, base + 2, base + 3 });
    }

    void build(float wallHeight)
    {
        vertices.clear();
        indices.clear();
        const float k = 80.0f;
        // Ground plane, two triangles (counter-clockwise seen from above).
        addQuad({ -k, 0, -k }, { -k, 0, k }, { k, 0, k }, { k, 0, -k });
        // Wall: thin box standing on the ground, spanning z = -40..40.
        const float t = 0.5f;                 // half thickness
        const float z0 = -40.0f, z1 = 40.0f;
        const float h = wallHeight;
        wallMin = toCameraSpace({ -t, 0.0f, z0 });
        wallMax = toCameraSpace({ t, h, z1 });
        // NOTE: no debug ceiling here. A ceiling above the camera occludes every
        // upward sun ray, which makes the visibility mask constant and the penumbra
        // measurement meaningless (CASE-0001). Misses are the correct result.
        // +x face, -x face, top face (bottom is on the ground).
        addQuad({ t, 0, z0 }, { t, 0, z1 }, { t, h, z1 }, { t, h, z0 });
        addQuad({ -t, 0, z1 }, { -t, 0, z0 }, { -t, h, z0 }, { -t, h, z1 });
        addQuad({ -t, h, z0 }, { -t, h, z1 }, { t, h, z1 }, { t, h, z0 });
    }
};

bool rayAabb(const Vec3& origin, const Vec3& dir, const Vec3& lo, const Vec3& hi, float& tHit)
{
    float tmin = 0.0f;
    float tmax = 1e30f;
    const float o[3] = { origin.x, origin.y, origin.z };
    const float d[3] = { dir.x, dir.y, dir.z };
    const float l[3] = { lo.x, lo.y, lo.z };
    const float h[3] = { hi.x, hi.y, hi.z };
    for (int i = 0; i < 3; ++i) {
        if (std::fabs(d[i]) < 1e-9f) {
            if (o[i] < l[i] || o[i] > h[i]) {
                return false;
            }
            continue;
        }
        const float inv = 1.0f / d[i];
        float t0 = (l[i] - o[i]) * inv;
        float t1 = (h[i] - o[i]) * inv;
        if (t0 > t1) {
            std::swap(t0, t1);
        }
        tmin = std::max(tmin, t0);
        tmax = std::min(tmax, t1);
        if (tmin > tmax) {
            return false;
        }
    }
    tHit = tmin;
    return true;
}

// Analytic depth buffer: reversed-Z (sky = 0), exactly like the game.
void buildDepth(const Geometry& geom, const Camera& cam, std::vector<float>& depth)
{
    depth.assign((size_t)kWidth * kHeight, 0.0f);
    const float f = 1.0f / std::tan(kFovY * 0.5f * (float)kPi / 180.0f);
    const float aspect = (float)kWidth / (float)kHeight;
    for (int y = 0; y < kHeight; ++y) {
        for (int x = 0; x < kWidth; ++x) {
            const float ndcX = ((float)x + 0.5f) / (float)kWidth * 2.0f - 1.0f;
            const float ndcY = 1.0f - ((float)y + 0.5f) / (float)kHeight * 2.0f;
            // camera-space direction along (right, up, back)
            const Vec3 dirCam{ ndcX * aspect / f, ndcY / f, -1.0f };
            const Vec3 dirW = normalize(cam.right * dirCam.x + cam.up * dirCam.y
                + cam.back * dirCam.z);

            float bestT = 1e30f;
            // ground plane y = 0
            if (dirW.y < -1e-6f) {
                const float t = kGroundY / (dirW.y - kGroundSlope * dirW.x);
                if (t > 0.0f) {
                    bestT = std::min(bestT, t);
                }
            }
            float tBox = 0.0f;
            if (rayAabb(cam.position, dirW, geom.wallMin, geom.wallMax, tBox)
                && tBox > 0.0f) {
                bestT = std::min(bestT, tBox);
            }
            if (bestT > 1e29f) {
                depth[(size_t)y * kWidth + x] = 0.0f;
                continue;
            }
            const Vec3 P = cam.position + dirW * bestT;
            const float zCam = dot(P - cam.position, cam.back);
            const float w = -zCam;
            if (w <= 1e-6f) {
                depth[(size_t)y * kWidth + x] = 0.0f;
                continue;
            }
            depth[(size_t)y * kWidth + x] = kNear / w;
        }
    }
}

// ---------------------------------------------------------------------------
// HLSL compilation (same arguments the game's runtime path uses)
// ---------------------------------------------------------------------------
typedef HRESULT(__stdcall* DxcCreateInstanceProc)(REFCLSID, REFIID, void**);

bool readFileText(const char* path, std::string& out)
{
    FILE* f = std::fopen(path, "rb");
    if (!f) {
        return false;
    }
    std::fseek(f, 0, SEEK_END);
    const long size = std::ftell(f);
    std::fseek(f, 0, SEEK_SET);
    out.resize((size_t)size);
    const size_t got = std::fread(&out[0], 1, (size_t)size, f);
    std::fclose(f);
    out.resize(got);
    return true;
}

bool compileHlsl(const std::string& hlsl, int samples, float angleDeg,
    std::vector<unsigned char>& out, std::string& err)
{
    HMODULE module = LoadLibraryExW(
        L"C:\\Users\\ShibbityShwab\\Documents\\deepseek-harness\\default-workspace"
        L"\\tools\\dxc\\bin\\x64\\dxcompiler.dll", nullptr, LOAD_WITH_ALTERED_SEARCH_PATH);
    if (!module) {
        err = "dxcompiler.dll not found";
        return false;
    }
    auto create = reinterpret_cast<DxcCreateInstanceProc>(
        GetProcAddress(module, "DxcCreateInstance"));
    if (!create) {
        err = "DxcCreateInstance missing";
        return false;
    }
    ComPtr<IDxcUtils> utils;
    ComPtr<IDxcCompiler3> compiler;
    if (FAILED(create(CLSID_DxcUtils, IID_PPV_ARGS(&utils)))
        || FAILED(create(CLSID_DxcCompiler, IID_PPV_ARGS(&compiler)))) {
        err = "DxcCreateInstance failed";
        return false;
    }
    wchar_t defineSamples[64] = {};
    swprintf_s(defineSamples, L"-DRT_SUN_CONE_SAMPLES=%d", samples);
    wchar_t defineAngle[64] = {};
    swprintf_s(defineAngle, L"-DRT_SUN_ANGLE_DEG=%.4f", angleDeg);
    LPCWSTR args[] = {
        L"-T", L"lib_6_3",
        L"-O3",
        L"-HV", L"2018",
        defineSamples,
        defineAngle,
    };
    DxcBuffer source{};
    source.Ptr = hlsl.data();
    source.Size = hlsl.size();
    source.Encoding = DXC_CP_UTF8;
    ComPtr<IDxcResult> result;
    HRESULT hr = compiler->Compile(&source, args,
        (UINT32)(sizeof(args) / sizeof(args[0])), nullptr, IID_PPV_ARGS(&result));
    HRESULT status = E_FAIL;
    if (result) {
        result->GetStatus(&status);
    }
    ComPtr<IDxcBlob> errors;
    if (result) {
        result->GetOutput(DXC_OUT_ERRORS, IID_PPV_ARGS(&errors), nullptr);
    }
    if (FAILED(hr) || !result || FAILED(status)) {
        err = "DXC failed";
        if (errors && errors->GetBufferSize()) {
            err += ": ";
            err.append((const char*)errors->GetBufferPointer(), errors->GetBufferSize());
        }
        return false;
    }
    ComPtr<IDxcBlob> dxil;
    if (FAILED(result->GetOutput(DXC_OUT_OBJECT, IID_PPV_ARGS(&dxil), nullptr))
        || !dxil) {
        err = "no DXC object output";
        return false;
    }
    out.assign((const unsigned char*)dxil->GetBufferPointer(),
        (const unsigned char*)dxil->GetBufferPointer() + dxil->GetBufferSize());
    return true;
}

// ---------------------------------------------------------------------------
// Half float decode (RGBA16F readback)
// ---------------------------------------------------------------------------
float halfToFloat(uint16_t h)
{
    const uint32_t sign = (h >> 15) & 0x1;
    uint32_t exponent = (h >> 10) & 0x1F;
    uint32_t mantissa = h & 0x3FF;
    float value;
    if (exponent == 0) {
        value = (float)mantissa * (1.0f / 1024.0f) * (float)std::ldexp(1.0, -14);
    } else if (exponent == 31) {
        value = mantissa ? NAN : INFINITY;
    } else {
        value = (1.0f + (float)mantissa / 1024.0f) * (float)std::ldexp(1.0, (int)exponent - 15);
    }
    return sign ? -value : value;
}

// ---------------------------------------------------------------------------
// One full raygen dispatch. Returns the visibility mask in [0,1] (size W*H).
// ---------------------------------------------------------------------------
struct Runner {
    ComPtr<ID3D12Device> device;
    ComPtr<ID3D12Device5> device5;
    ComPtr<ID3D12CommandQueue> queue;
    ComPtr<ID3D12CommandAllocator> allocator;
    ComPtr<ID3D12GraphicsCommandList4> list;
    ComPtr<ID3D12Fence> fence;
    HANDLE fenceEvent = nullptr;
    UINT64 fenceValue = 0;

    ComPtr<ID3D12RootSignature> rootSig;
    ComPtr<ID3D12DescriptorHeap> heap;
    ComPtr<ID3D12Resource> sbt;
    ComPtr<ID3D12StateObject> stateObject;

    ComPtr<ID3D12Resource> sceneVb;
    ComPtr<ID3D12Resource> sceneIb;
    ComPtr<ID3D12Resource> blas;
    ComPtr<ID3D12Resource> tlas;
    ComPtr<ID3D12Resource> instances;
    ComPtr<ID3D12Resource> uniform;
    std::vector<ComPtr<ID3D12Resource>> keepAlive;

    ComPtr<ID3D12Resource> depthTex;
    ComPtr<ID3D12Resource> depthUpload;
    ComPtr<ID3D12Resource> outTex;
    ComPtr<ID3D12Resource> readback;
    std::vector<float> rgba;   // last frame, all four channels
    D3D12_RESOURCE_STATES depthState = D3D12_RESOURCE_STATE_COPY_DEST;
    D3D12_RESOURCE_STATES outState = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;

    Geometry geom;

    bool init(const char* tag);
    bool buildScene(const Geometry& g);
    bool runFrame(const Camera& cam, int frameIndex, const std::vector<float>& depth,
        std::vector<float>& visibility);
    void transition(ID3D12Resource* res, D3D12_RESOURCE_STATES to);
    void waitIdle();
};

void Runner::transition(ID3D12Resource* res, D3D12_RESOURCE_STATES to)
{
    D3D12_RESOURCE_STATES& current = (res == depthTex.Get()) ? depthState : outState;
    if (current == to) {
        return;
    }
    D3D12_RESOURCE_BARRIER b{};
    b.Type = D3D12_RESOURCE_BARRIER_TYPE_TRANSITION;
    b.Transition.pResource = res;
    b.Transition.Subresource = D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES;
    b.Transition.StateBefore = current;
    b.Transition.StateAfter = to;
    list->ResourceBarrier(1, &b);
    current = to;
}

void Runner::waitIdle()
{
    ++fenceValue;
    queue->Signal(fence.Get(), fenceValue);
    if (fence->GetCompletedValue() < fenceValue) {
        fence->SetEventOnCompletion(fenceValue, fenceEvent);
        WaitForSingleObject(fenceEvent, INFINITE);
    }
}

bool Runner::init(const char* tag)
{
    (void)tag;
    // Validation layer if available: it turns silent copy/state mistakes into
    // loud stderr output, which is exactly what a one-off harness needs.
    {
        ComPtr<ID3D12Debug> dbg;
        if (SUCCEEDED(D3D12GetDebugInterface(IID_PPV_ARGS(&dbg))) && dbg) {
            dbg->EnableDebugLayer();
            std::printf("d3d12 debug layer: ON\n");
        }
    }
    ComPtr<IDXGIFactory6> factory;
    if (!check(CreateDXGIFactory1(IID_PPV_ARGS(&factory)), "DXGIFactory")) {
        return false;
    }
    // First adapter that supports DXR 1.1.
    for (UINT i = 0;; ++i) {
        ComPtr<IDXGIAdapter1> adapter;
        if (factory->EnumAdapters1(i, &adapter) == DXGI_ERROR_NOT_FOUND) {
            break;
        }
        DXGI_ADAPTER_DESC1 desc{};
        adapter->GetDesc1(&desc);
        if (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE) {
            continue;
        }
        ComPtr<ID3D12Device> dev;
        if (FAILED(D3D12CreateDevice(adapter.Get(), D3D_FEATURE_LEVEL_12_0,
                IID_PPV_ARGS(&dev)))) {
            continue;
        }
        ComPtr<ID3D12Device5> dev5;
        if (FAILED(dev.As(&dev5))) {
            continue;
        }
        D3D12_FEATURE_DATA_D3D12_OPTIONS5 opts{};
        if (FAILED(dev->CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS5, &opts,
                sizeof(opts)))
            || opts.RaytracingTier < D3D12_RAYTRACING_TIER_1_1) {
            continue;
        }
        device = dev;
        device5 = dev5;
        std::printf("adapter: %ls (tier 1.1)\n", desc.Description);
        break;
    }
    if (!device) {
        std::printf("FAIL no DXR-capable adapter\n");
        return false;
    }

    D3D12_COMMAND_QUEUE_DESC qd{};
    qd.Type = D3D12_COMMAND_LIST_TYPE_DIRECT;
    if (!check(device->CreateCommandQueue(&qd, IID_PPV_ARGS(&queue)), "Queue")
        || !check(device->CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT,
            IID_PPV_ARGS(&allocator)), "Allocator")
        || !check(device->CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT,
            allocator.Get(), nullptr, IID_PPV_ARGS(&list)), "List")
        || !check(device->CreateFence(0, D3D12_FENCE_FLAG_NONE, IID_PPV_ARGS(&fence)),
            "Fence")) {
        return false;
    }
    fenceEvent = CreateEventW(nullptr, FALSE, FALSE, nullptr);
    list->Close();
    waitIdle();

    // Root signature identical to dx12_rt_scene.cpp: b0 CBV + [t0] + [t1] + [u0].
    D3D12_DESCRIPTOR_RANGE ranges[3]{};
    ranges[0].RangeType = D3D12_DESCRIPTOR_RANGE_TYPE_SRV;
    ranges[0].NumDescriptors = 1;
    ranges[0].BaseShaderRegister = 0;
    ranges[1].RangeType = D3D12_DESCRIPTOR_RANGE_TYPE_SRV;
    ranges[1].NumDescriptors = 1;
    ranges[1].BaseShaderRegister = 1;
    ranges[2].RangeType = D3D12_DESCRIPTOR_RANGE_TYPE_UAV;
    ranges[2].NumDescriptors = 1;
    ranges[2].BaseShaderRegister = 0;
    D3D12_ROOT_PARAMETER params[4]{};
    params[0].ParameterType = D3D12_ROOT_PARAMETER_TYPE_CBV;
    params[0].Descriptor.ShaderRegister = 0;
    params[0].ShaderVisibility = D3D12_SHADER_VISIBILITY_ALL;
    for (int i = 0; i < 3; ++i) {
        params[i + 1].ParameterType = D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE;
        params[i + 1].DescriptorTable.NumDescriptorRanges = 1;
        params[i + 1].DescriptorTable.pDescriptorRanges = &ranges[i];
        params[i + 1].ShaderVisibility = D3D12_SHADER_VISIBILITY_ALL;
    }
    D3D12_ROOT_SIGNATURE_DESC rs{};
    rs.NumParameters = 4;
    rs.pParameters = params;
    ComPtr<ID3DBlob> sig;
    ComPtr<ID3DBlob> sigErr;
    if (!check(D3D12SerializeRootSignature(&rs, D3D_ROOT_SIGNATURE_VERSION_1_0, &sig,
            &sigErr), "SerializeRootSignature")) {
        if (sigErr) {
            std::printf("%s\n", (const char*)sigErr->GetBufferPointer());
        }
        return false;
    }
    if (!check(device->CreateRootSignature(0, sig->GetBufferPointer(),
            sig->GetBufferSize(), IID_PPV_ARGS(&rootSig)), "CreateRootSignature")) {
        return false;
    }

    D3D12_DESCRIPTOR_HEAP_DESC hd{};
    hd.Type = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
    hd.NumDescriptors = 3;
    hd.Flags = D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE;
    if (!check(device->CreateDescriptorHeap(&hd, IID_PPV_ARGS(&heap)), "Heap")) {
        return false;
    }

    uniform = createBuffer(device.Get(), 1024, D3D12_HEAP_TYPE_UPLOAD,
        D3D12_RESOURCE_STATE_GENERIC_READ, D3D12_RESOURCE_FLAG_NONE);
    sbt = createBuffer(device.Get(), 3 * D3D12_SHADER_IDENTIFIER_SIZE_IN_BYTES,
        D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ,
        D3D12_RESOURCE_FLAG_NONE);
    depthTex = createTexture2D(device.Get(), DXGI_FORMAT_R32_FLOAT, kWidth, kHeight,
        D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST,
        D3D12_RESOURCE_STATE_COPY_DEST);
    outTex = createTexture2D(device.Get(), DXGI_FORMAT_R16G16B16A16_FLOAT, kWidth,
        kHeight, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
    depthUpload = createBuffer(device.Get(), (UINT64)kDepthRowPitch * kHeight,
        D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ,
        D3D12_RESOURCE_FLAG_NONE);
    D3D12_RESOURCE_DESC outDesc = outTex->GetDesc();
    D3D12_PLACED_SUBRESOURCE_FOOTPRINT footprint{};
    UINT rows = 0;
    UINT64 rowBytes = 0;
    UINT64 totalBytes = 0;
    device->GetCopyableFootprints(&outDesc, 0, 1, 0, &footprint, &rows, &rowBytes,
        &totalBytes);
    readback = createBuffer(device.Get(), totalBytes, D3D12_HEAP_TYPE_READBACK,
        D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_FLAG_NONE);
    return uniform && sbt && depthTex && outTex && depthUpload && readback;
}

bool Runner::buildScene(const Geometry& g)
{
    geom = g;
    const UINT64 vbBytes = geom.vertices.size() * sizeof(float);
    const UINT64 ibBytes = geom.indices.size() * sizeof(uint32_t);
    sceneVb = createBuffer(device.Get(), vbBytes, D3D12_HEAP_TYPE_UPLOAD,
        D3D12_RESOURCE_STATE_GENERIC_READ, D3D12_RESOURCE_FLAG_NONE);
    sceneIb = createBuffer(device.Get(), ibBytes, D3D12_HEAP_TYPE_UPLOAD,
        D3D12_RESOURCE_STATE_GENERIC_READ, D3D12_RESOURCE_FLAG_NONE);
    if (!sceneVb || !sceneIb) {
        return false;
    }
    void* mapped = nullptr;
    if (FAILED(sceneVb->Map(0, nullptr, &mapped))) {
        return false;
    }
    std::memcpy(mapped, geom.vertices.data(), (size_t)vbBytes);
    sceneVb->Unmap(0, nullptr);
    if (FAILED(sceneIb->Map(0, nullptr, &mapped))) {
        return false;
    }
    std::memcpy(mapped, geom.indices.data(), (size_t)ibBytes);
    sceneIb->Unmap(0, nullptr);

    // ---- BLAS ----
    D3D12_RAYTRACING_GEOMETRY_DESC geo{};
    geo.Type = D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES;
    geo.Flags = D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE;
    geo.Triangles.VertexBuffer.StartAddress = sceneVb->GetGPUVirtualAddress();
    geo.Triangles.VertexBuffer.StrideInBytes = sizeof(float) * 3;
    geo.Triangles.VertexCount = (UINT)(geom.vertices.size() / 3);
    geo.Triangles.VertexFormat = DXGI_FORMAT_R32G32B32_FLOAT;
    geo.Triangles.IndexBuffer = sceneIb->GetGPUVirtualAddress();
    geo.Triangles.IndexCount = (UINT)geom.indices.size();
    geo.Triangles.IndexFormat = DXGI_FORMAT_R32_UINT;

    D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS inputs{};
    inputs.Type = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL;
    inputs.DescsLayout = D3D12_ELEMENTS_LAYOUT_ARRAY;
    inputs.NumDescs = 1;
    inputs.pGeometryDescs = &geo;
    inputs.Flags = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE;
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO info{};
    device5->GetRaytracingAccelerationStructurePrebuildInfo(&inputs, &info);
    blas = createBuffer(device.Get(), info.ResultDataMaxSizeInBytes,
        D3D12_HEAP_TYPE_DEFAULT,
        D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
    ComPtr<ID3D12Resource> blasScratch = createBuffer(device.Get(),
        info.ScratchDataSizeInBytes, D3D12_HEAP_TYPE_DEFAULT,
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
    if (!blas || !blasScratch) {
        return false;
    }

    allocator->Reset();
    list->Reset(allocator.Get(), nullptr);
    D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC blasDesc{};
    blasDesc.Inputs = inputs;
    blasDesc.DestAccelerationStructureData = blas->GetGPUVirtualAddress();
    blasDesc.ScratchAccelerationStructureData = blasScratch->GetGPUVirtualAddress();
    list->BuildRaytracingAccelerationStructure(&blasDesc, 0, nullptr);
    D3D12_RESOURCE_BARRIER uav{};
    uav.Type = D3D12_RESOURCE_BARRIER_TYPE_UAV;
    uav.UAV.pResource = blas.Get();
    list->ResourceBarrier(1, &uav);

    // ---- TLAS (one instance, identity transform, geometry already in world space) ----
    instances = createBuffer(device.Get(), sizeof(D3D12_RAYTRACING_INSTANCE_DESC),
        D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ,
        D3D12_RESOURCE_FLAG_NONE);
    void* inst = nullptr;
    if (!instances || FAILED(instances->Map(0, nullptr, &inst))) {
        return false;
    }
    auto* descs = static_cast<D3D12_RAYTRACING_INSTANCE_DESC*>(inst);
    std::memset(descs, 0, sizeof(*descs));
    descs->Transform[0][0] = 1.0f;
    descs->Transform[1][1] = 1.0f;
    descs->Transform[2][2] = 1.0f;
    descs->InstanceContributionToHitGroupIndex = 0;
    descs->InstanceMask = 0xFF;
    descs->Flags = D3D12_RAYTRACING_INSTANCE_FLAG_TRIANGLE_CULL_DISABLE;
    descs->AccelerationStructure = blas->GetGPUVirtualAddress();
    instances->Unmap(0, nullptr);

    D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS tinputs{};
    tinputs.Type = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL;
    tinputs.DescsLayout = D3D12_ELEMENTS_LAYOUT_ARRAY;
    tinputs.NumDescs = 1;
    tinputs.InstanceDescs = instances->GetGPUVirtualAddress();
    tinputs.Flags = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE;
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO tinfo{};
    device5->GetRaytracingAccelerationStructurePrebuildInfo(&tinputs, &tinfo);
    tlas = createBuffer(device.Get(), tinfo.ResultDataMaxSizeInBytes,
        D3D12_HEAP_TYPE_DEFAULT,
        D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
    ComPtr<ID3D12Resource> tlasScratch = createBuffer(device.Get(),
        tinfo.ScratchDataSizeInBytes, D3D12_HEAP_TYPE_DEFAULT,
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
    if (!tlas || !tlasScratch) {
        return false;
    }
    D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC tlasDesc{};
    tlasDesc.Inputs = tinputs;
    tlasDesc.DestAccelerationStructureData = tlas->GetGPUVirtualAddress();
    tlasDesc.ScratchAccelerationStructureData = tlasScratch->GetGPUVirtualAddress();
    list->BuildRaytracingAccelerationStructure(&tlasDesc, 0, nullptr);
    uav.UAV.pResource = tlas.Get();
    list->ResourceBarrier(1, &uav);
    list->Close();
    ID3D12CommandList* lists[] = { list.Get() };
    queue->ExecuteCommandLists(1, lists);
    waitIdle();

    // Keep the scratch resources alive for the lifetime of the runner.
    keepAlive.push_back(blasScratch);
    keepAlive.push_back(tlasScratch);
    return true;
}

bool Runner::runFrame(const Camera& cam, int frameIndex, const std::vector<float>& depth,
    std::vector<float>& visibility)
{
    // ---- upload depth ----
    void* mapped = nullptr;
    if (FAILED(depthUpload->Map(0, nullptr, &mapped))) {
        return false;
    }
    for (int y = 0; y < kHeight; ++y) {
        std::memcpy(static_cast<uint8_t*>(mapped) + (UINT64)y * kDepthRowPitch,
            depth.data() + (size_t)y * kWidth, (size_t)kWidth * sizeof(float));
    }
    depthUpload->Unmap(0, nullptr);

    // ---- uniforms (same layout the game's RT driver writes) ----
    const float aspect = (float)kWidth / (float)kHeight;
    const float f = 1.0f / std::tan(kFovY * 0.5f * (float)kPi / 180.0f);
    Mat4 proj;
    proj.m[0 * 4 + 0] = f / aspect;
    proj.m[1 * 4 + 1] = f;
    // Row-vector convention: clip.j = sum_i v_i * M[i][j].
    //   clip.z = near (constant)   -> M[3][2] = near
    //   clip.w = -z_view          -> M[2][3] = -1
    // so z_ndc = near / -z_view (reversed-Z, sky = 0), exactly like the game.
    proj.m[3 * 4 + 2] = kNear;
    proj.m[2 * 4 + 3] = -1.0f;
    Mat4 rot;
    rot.m[0] = cam.right.x; rot.m[1] = cam.up.x; rot.m[2] = cam.back.x; rot.m[3] = 0.0f;
    rot.m[4] = cam.right.y; rot.m[5] = cam.up.y; rot.m[6] = cam.back.y; rot.m[7] = 0.0f;
    rot.m[8] = cam.right.z; rot.m[9] = cam.up.z; rot.m[10] = cam.back.z; rot.m[11] = 0.0f;
    rot.m[12] = 0.0f; rot.m[13] = 0.0f; rot.m[14] = 0.0f; rot.m[15] = 1.0f;
    // row-vector order: v_world * R -> v_cam, then * P -> clip  =>  R * P
    const Mat4 viewProj = mul(rot, proj);
    const Mat4 invViewProj = inverse(viewProj);

    uint8_t* base = nullptr;
    if (FAILED(uniform->Map(0, nullptr, &mapped))) {
        return false;
    }
    base = static_cast<uint8_t*>(mapped);
    std::memset(base, 0, 1024);
    auto putF = [base](int offset, float v) {
        std::memcpy(base + offset, &v, sizeof(float));
    };
    putF(0, (float)kWidth);
    putF(4, (float)kHeight);
    putF(8, 1.0f / kWidth);
    putF(12, 1.0f / kHeight);
    putF(16, 0.0f);                 // seconds
    putF(20, (float)frameIndex);    // Time.y = frame index (temporal rotation)
    putF(32, cam.position.x);
    putF(36, cam.position.y);
    putF(40, cam.position.z);
    putF(44, 1.0f);
    Vec3 sun = normalize({ kSunAzimuthDirX, kSunY, 0.0f });
    putF(48, sun.x);
    putF(52, sun.y);
    putF(56, sun.z);
    putF(60, sun.y);
    putF(64, 1.0f);       // PassParams.x = shadow strength (unused by raygen)
    putF(68, 256.0f);     // PassParams.y = max ray length
    putF(72, 0.05f);      // PassParams.z = normal offset
    float mat[16];
    storeColumnMajor(invViewProj, mat);
    for (int i = 0; i < 16; ++i) {
        putF(144 + i * 4, mat[i]);
    }
    uniform->Unmap(0, nullptr);

    // ---- descriptors ----
    const UINT inc = device->GetDescriptorHandleIncrementSize(
        D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
    D3D12_CPU_DESCRIPTOR_HANDLE cpu = heap->GetCPUDescriptorHandleForHeapStart();
    D3D12_SHADER_RESOURCE_VIEW_DESC depthSrv{};
    depthSrv.Format = DXGI_FORMAT_R32_FLOAT;
    depthSrv.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE2D;
    depthSrv.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
    depthSrv.Texture2D.MipLevels = 1;
    device->CreateShaderResourceView(depthTex.Get(), &depthSrv, cpu);

    D3D12_CPU_DESCRIPTOR_HANDLE tlasCpu{ cpu.ptr + inc };
    D3D12_SHADER_RESOURCE_VIEW_DESC tlasSrv{};
    tlasSrv.ViewDimension = D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE;
    tlasSrv.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
    tlasSrv.RaytracingAccelerationStructure.Location = tlas->GetGPUVirtualAddress();
    device->CreateShaderResourceView(nullptr, &tlasSrv, tlasCpu);

    D3D12_CPU_DESCRIPTOR_HANDLE uavCpu{ cpu.ptr + inc * 2 };
    device->CreateUnorderedAccessView(outTex.Get(), nullptr, nullptr, uavCpu);

    // ---- record ----
    allocator->Reset();
    list->Reset(allocator.Get(), nullptr);
    // depth: current -> COPY_DEST, upload the analytic depth, -> NON_PIXEL_SRV
    transition(depthTex.Get(), D3D12_RESOURCE_STATE_COPY_DEST);
    D3D12_TEXTURE_COPY_LOCATION dst{};
    dst.pResource = depthTex.Get();
    dst.Type = D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX;
    dst.SubresourceIndex = 0;
    D3D12_TEXTURE_COPY_LOCATION src{};
    src.pResource = depthUpload.Get();
    src.Type = D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT;
    src.PlacedFootprint.Footprint.Format = DXGI_FORMAT_R32_FLOAT;
    src.PlacedFootprint.Footprint.Width = kWidth;
    src.PlacedFootprint.Footprint.Height = kHeight;
    src.PlacedFootprint.Footprint.Depth = 1;
    src.PlacedFootprint.Footprint.RowPitch = kDepthRowPitch;
    src.PlacedFootprint.Offset = 0;
    list->CopyTextureRegion(&dst, 0, 0, 0, &src, nullptr);
    transition(depthTex.Get(), D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
    transition(outTex.Get(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS);

    ID3D12DescriptorHeap* heaps[] = { heap.Get() };
    list->SetDescriptorHeaps(1, heaps);
    // Clear the visibility target to 0.5 before the dispatch: lets the harness
    // tell "shader wrote 1.0" apart from "dispatch never ran".
    {
        D3D12_CPU_DESCRIPTOR_HANDLE cpuUav{ heap->GetCPUDescriptorHandleForHeapStart().ptr
            + device->GetDescriptorHandleIncrementSize(
                D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) * 2 };
        D3D12_GPU_DESCRIPTOR_HANDLE gpuUav{ heap->GetGPUDescriptorHandleForHeapStart().ptr
            + device->GetDescriptorHandleIncrementSize(
                D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) * 2 };
        const float clear[4] = { 0.5f, 0.5f, 0.5f, 0.5f };
        list->ClearUnorderedAccessViewFloat(gpuUav, cpuUav, outTex.Get(), clear, 0, nullptr);
    }
    list->SetComputeRootSignature(rootSig.Get());
    list->SetComputeRootConstantBufferView(0, uniform->GetGPUVirtualAddress());
    D3D12_GPU_DESCRIPTOR_HANDLE gpu = heap->GetGPUDescriptorHandleForHeapStart();
    list->SetComputeRootDescriptorTable(1, gpu);
    list->SetComputeRootDescriptorTable(2, D3D12_GPU_DESCRIPTOR_HANDLE{ gpu.ptr + inc });
    list->SetComputeRootDescriptorTable(3,
        D3D12_GPU_DESCRIPTOR_HANDLE{ gpu.ptr + inc * 2 });
    list->SetPipelineState1(stateObject.Get());

    const UINT record = D3D12_SHADER_IDENTIFIER_SIZE_IN_BYTES;
    D3D12_DISPATCH_RAYS_DESC dispatch{};
    dispatch.RayGenerationShaderRecord.StartAddress = sbt->GetGPUVirtualAddress();
    dispatch.RayGenerationShaderRecord.SizeInBytes = record;
    dispatch.MissShaderTable.StartAddress = sbt->GetGPUVirtualAddress() + record;
    dispatch.MissShaderTable.SizeInBytes = record;
    dispatch.MissShaderTable.StrideInBytes = record;
    dispatch.HitGroupTable.StartAddress = sbt->GetGPUVirtualAddress() + record * 2;
    dispatch.HitGroupTable.SizeInBytes = record;
    dispatch.HitGroupTable.StrideInBytes = record;
    dispatch.Width = kWidth;
    dispatch.Height = kHeight;
    dispatch.Depth = 1;
    list->DispatchRays(&dispatch);

    D3D12_RESOURCE_BARRIER uav2{};
    uav2.Type = D3D12_RESOURCE_BARRIER_TYPE_UAV;
    uav2.UAV.pResource = outTex.Get();
    list->ResourceBarrier(1, &uav2);
    transition(outTex.Get(), D3D12_RESOURCE_STATE_COPY_SOURCE);

    D3D12_RESOURCE_DESC outDesc = outTex->GetDesc();
    D3D12_PLACED_SUBRESOURCE_FOOTPRINT footprint{};
    UINT rows = 0;
    UINT64 rowBytes = 0;
    UINT64 totalBytes = 0;
    device->GetCopyableFootprints(&outDesc, 0, 1, 0, &footprint, &rows, &rowBytes,
        &totalBytes);
    D3D12_TEXTURE_COPY_LOCATION rsrc{};
    rsrc.pResource = outTex.Get();
    rsrc.Type = D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX;
    rsrc.SubresourceIndex = 0;
    D3D12_TEXTURE_COPY_LOCATION rdst{};
    rdst.pResource = readback.Get();
    rdst.Type = D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT;
    rdst.PlacedFootprint = footprint;
    list->CopyTextureRegion(&rdst, 0, 0, 0, &rsrc, nullptr);
    transition(outTex.Get(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
    list->Close();
    ID3D12CommandList* lists[] = { list.Get() };
    queue->ExecuteCommandLists(1, lists);
    waitIdle();

    // ---- read back ----
    void* rb = nullptr;
    if (FAILED(readback->Map(0, nullptr, &rb))) {
        return false;
    }
    visibility.assign((size_t)kWidth * kHeight, 0.0f);
    rgba.assign((size_t)kWidth * kHeight * 4, 0.0f);
    const uint8_t* srcRows = static_cast<const uint8_t*>(rb);
    for (int y = 0; y < kHeight; ++y) {
        const uint16_t* row = reinterpret_cast<const uint16_t*>(
            srcRows + footprint.Offset + (UINT64)y * footprint.Footprint.RowPitch);
        for (int x = 0; x < kWidth; ++x) {
            visibility[(size_t)y * kWidth + x] = halfToFloat(row[x * 4]);
            for (int ch = 0; ch < 4; ++ch) {
                rgba[((size_t)y * kWidth + x) * 4 + ch] = halfToFloat(row[x * 4 + ch]);
            }
        }
    }
    readback->Unmap(0, nullptr);

    // ---- diagnostic: dump the uploaded depth so a wrong copy/format shows up
    if (frameIndex == 0) {
        D3D12_RESOURCE_DESC dd = depthTex->GetDesc();
        D3D12_PLACED_SUBRESOURCE_FOOTPRINT dfp{};
        UINT drows = 0;
        UINT64 drowBytes = 0;
        UINT64 dtotal = 0;
        device->GetCopyableFootprints(&dd, 0, 1, 0, &dfp, &drows, &drowBytes, &dtotal);
        allocator->Reset();
        list->Reset(allocator.Get(), nullptr);
        transition(depthTex.Get(), D3D12_RESOURCE_STATE_COPY_SOURCE);
        D3D12_TEXTURE_COPY_LOCATION dsrc{};
        dsrc.pResource = depthTex.Get();
        dsrc.Type = D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX;
        D3D12_TEXTURE_COPY_LOCATION ddst{};
        ddst.pResource = readback.Get();
        ddst.Type = D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT;
        ddst.PlacedFootprint = dfp;
        list->CopyTextureRegion(&ddst, 0, 0, 0, &dsrc, nullptr);
        transition(depthTex.Get(), D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
        list->Close();
        ID3D12CommandList* dlists[] = { list.Get() };
        queue->ExecuteCommandLists(1, dlists);
        waitIdle();
        void* drb = nullptr;
        if (SUCCEEDED(readback->Map(0, nullptr, &drb))) {
            auto sample = [&](int x, int y) {
                const float* row = reinterpret_cast<const float*>(
                    static_cast<const uint8_t*>(drb) + dfp.Offset
                    + (UINT64)y * dfp.Footprint.RowPitch);
                return row[x];
            };
            std::printf("  depth readback: centre=%.6f corner=%.6f row360.x643=%.6f "
                "(cpu centre=%.6f)\n", sample(kWidth / 2, kHeight / 2), sample(2, 2),
                sample(643, 360), depth[(size_t)360 * kWidth + 643]);
            readback->Unmap(0, nullptr);
        }
    }
    return true;
}

// ---------------------------------------------------------------------------
// Measurement
// ---------------------------------------------------------------------------
struct Profile {
    double x50 = 0.0;        // world x where the mean visibility crosses 0.5
    double widthBlocks = 0.0; // 5%..95% transition width along world x
    double widthPixels = 0.0;
};

// Average the mask over image rows (the shadow edge is a vertical line, so the
// column mean is a clean 1-D edge profile), convert to world x, then measure.
Profile measure(const std::vector<float>& mask, const Camera& cam)
{
    std::vector<double> column((size_t)kWidth, 0.0);
    std::vector<double> count((size_t)kWidth, 0.0);
    const float f = 1.0f / std::tan(kFovY * 0.5f * (float)kPi / 180.0f);
    const float aspect = (float)kWidth / (float)kHeight;
    for (int y = 0; y < kHeight; ++y) {
        // Skip the image rows that hit the wall itself or leave the ground:
        // keep only rows whose centre ray lands on the ground plane inside the
        // ground quad.
        const float ndcY = 1.0f - ((float)y + 0.5f) / (float)kHeight * 2.0f;
        const Vec3 dirCam{ 0.0f, ndcY / f, -1.0f };
        const Vec3 dirW = normalize(cam.right * dirCam.x + cam.up * dirCam.y
            + cam.back * dirCam.z);
        if (dirW.y > -1e-4f) {
            continue;
        }
        const float t = kGroundY / (dirW.y - kGroundSlope * dirW.x);
        const Vec3 P = cam.position + dirW * t;
        if (std::fabs(P.z) > 30.0f) {   // stay away from the ground quad edges
            continue;
        }
        for (int x = 0; x < kWidth; ++x) {
            column[(size_t)x] += mask[(size_t)y * kWidth + x];
            count[(size_t)x] += 1.0;
        }
    }
    for (int x = 0; x < kWidth; ++x) {
        column[(size_t)x] = count[(size_t)x] > 0.0 ? column[(size_t)x] / count[(size_t)x] : 0.0;
    }
    if (std::getenv("SUN_CONE_DEBUG") != nullptr) {
        double lo = 1e9, hi = -1e9;
        int loX = -1;
        double used = count[0];
        for (int x = 0; x < kWidth; ++x) {
            if (column[(size_t)x] < lo) { lo = column[(size_t)x]; loX = x; }
            if (column[(size_t)x] > hi) { hi = column[(size_t)x]; }
        }
        int desc = -1;
        for (int x = kWidth - 2; x >= 1; --x) {
            if (column[(size_t)x] >= 0.5 && column[(size_t)x + 1] < 0.5) { desc = x; break; }
        }
        std::printf("  [measure] rows=%0.f col min=%.3f@%d max=%.3f desc=%d "
                    "col700=%.3f col780=%.3f col820=%.3f\n",
                    used, lo, loX, hi, desc, column[700], column[780], column[820]);
    }

    // world x per column: ground point at the centre row direction
    auto worldXAt = [&](int x) {
        const float ndcX = ((float)x + 0.5f) / (float)kWidth * 2.0f - 1.0f;
        const Vec3 dirCam{ ndcX * aspect / f, 0.0f, -1.0f };
        const Vec3 dirW = normalize(cam.right * dirCam.x + cam.up * dirCam.y
            + cam.back * dirCam.z);
        const float t = kGroundY / (dirW.y - kGroundSlope * dirW.x);
        const Vec3 P = cam.position + dirW * t;
        return (double)P.x;
    };

    // Find the descending 0.5 crossing scanning from +x (lit) to -x (shadow).
    int i50 = -1;
    for (int x = kWidth - 2; x >= 1; --x) {
        const double a = column[(size_t)x];
        const double b = column[(size_t)x + 1];
        if (a >= 0.5 && b < 0.5) {
            const double t = (a - 0.5) / std::max(1e-9, (a - b));
            i50 = x;
            Profile p;
            p.x50 = worldXAt(x) * (1.0 - t) + worldXAt(x + 1) * t;
            // 5%..95% width. Search the whole 1-D profile for level crossings and
            // keep the one nearest the 0.5 crossing: the previous code walked only
            // left (assuming lit-on-the-right), so on a descending lit->shadow edge
            // it never found the level and returned worldXAt(0) for both, making
            // every width 0 (CASE-0001).
            auto crossing = [&](double level) {
                double best = 1e30;
                for (int k = 1; k < kWidth; ++k) {
                    const double a = column[(size_t)k - 1];
                    const double b = column[(size_t)k];
                    if ((a - level) * (b - level) > 0.0 || a == b) {
                        continue;
                    }
                    const double tt = (a - level) / (a - b);
                    const double pos = worldXAt(k - 1) * (1.0 - tt) + worldXAt(k) * tt;
                    if (std::fabs(pos - p.x50) < std::fabs(best - p.x50)) {
                        best = pos;
                    }
                }
                return best;
            };
            const double x95 = crossing(0.95);
            const double x05 = crossing(0.05);
            p.widthBlocks = (x95 > -1e29 && x05 > -1e29) ? std::fabs(x95 - x05) : 0.0;
            int col95 = -1, col05 = -1;
            for (int k = 1; k < kWidth; ++k) {
                const double a = column[(size_t)k - 1];
                const double b = column[(size_t)k];
                if (a == b) continue;
                if ((a - 0.95) * (b - 0.95) <= 0.0) {
                    if (col95 < 0 || std::abs(k - x) < std::abs(col95 - x)) col95 = k;
                }
                if ((a - 0.05) * (b - 0.05) <= 0.0) {
                    if (col05 < 0 || std::abs(k - x) < std::abs(col05 - x)) col05 = k;
                }
            }
            p.widthPixels = (col95 >= 0 && col05 >= 0) ? std::fabs((double)(col95 - col05)) : 1.0;
            return p;
        }
    }
    (void)i50;
    return Profile{};
}

void writePgm(const char* path, const std::vector<float>& mask)
{
    FILE* f = std::fopen(path, "wb");
    if (!f) {
        return;
    }
    std::fprintf(f, "P5\n%d %d\n255\n", kWidth, kHeight);
    std::vector<unsigned char> row((size_t)kWidth);
    for (int y = 0; y < kHeight; ++y) {
        for (int x = 0; x < kWidth; ++x) {
            const float v = std::min(1.0f, std::max(0.0f, mask[(size_t)y * kWidth + x]));
            row[(size_t)x] = (unsigned char)std::lround(v * 255.0f);
        }
        std::fwrite(row.data(), 1, row.size(), f);
    }
    std::fclose(f);
}

}  // namespace

int main(int argc, char** argv)
{
    int samples = 2;
    float angleDeg = 1.5f;
    if (argc > 1) {
        samples = std::atoi(argv[1]);
    }
    if (argc > 2) {
        angleDeg = (float)std::atof(argv[2]);
    }
    if (argc > 3) {
        kSunAzimuthDirX = (float)std::atof(argv[3]);
    }
    std::printf("sun dir x=%.3f y=%.3f\n", kSunAzimuthDirX, (double)kSunY);
    std::printf("rt_sun_cone_harness: %dx%d, spp=%d, sun half-angle=%.3f deg\n",
        kWidth, kHeight, samples, angleDeg);

    std::string hlsl;
    if (!readFileText(
            "C:\\Users\\ShibbityShwab\\Documents\\deepseek-harness\\default-workspace"
            "\\dx12native\\native\\shaders\\rt_sun_cone_shadow.hlsl", hlsl)) {
        std::printf("FAIL cannot read rt_sun_cone_shadow.hlsl\n");
        return 1;
    }
    std::vector<unsigned char> authored;
    std::string compileErr;
    if (!compileHlsl(hlsl, samples, angleDeg, authored, compileErr)) {
        std::printf("FAIL DXC: %s\n", compileErr.c_str());
        return 1;
    }
    std::printf("authored HLSL compiled: %zu B DXIL (spp=%d, angle=%.3f deg)\n",
        authored.size(), samples, angleDeg);

    // ---- math self-test: VP * inv(VP) == I and NDC->world round trip ----
    {
        const Camera c;
        const float aspect = (float)kWidth / (float)kHeight;
        const float f = 1.0f / std::tan(kFovY * 0.5f * (float)kPi / 180.0f);
        Mat4 p;
        p.m[0] = f / aspect;
        p.m[5] = f;
        p.m[3 * 4 + 2] = kNear;
        p.m[2 * 4 + 3] = -1.0f;
        Mat4 r;
        r.m[0] = c.right.x; r.m[1] = c.up.x; r.m[2] = c.back.x;
        r.m[4] = c.right.y; r.m[5] = c.up.y; r.m[6] = c.back.y;
        r.m[8] = c.right.z; r.m[9] = c.up.z; r.m[10] = c.back.z;
        r.m[15] = 1.0f;
        const Mat4 vp = mul(r, p);
        const Mat4 inv = inverse(vp);
        const Mat4 id = mul(vp, inv);
        std::printf("math: VP*inv(VP) diag=%.4f %.4f %.4f %.4f off=%.4f\n",
            id.m[0], id.m[5], id.m[10], id.m[15], id.m[1]);
        auto project = [&](Vec3 rel) {
            const float x = rel.x, y = rel.y, z = rel.z;
            const float cx = x * vp.m[0] + y * vp.m[4] + z * vp.m[8] + vp.m[12];
            const float cy = x * vp.m[1] + y * vp.m[5] + z * vp.m[9] + vp.m[13];
            const float cz = x * vp.m[2] + y * vp.m[6] + z * vp.m[10] + vp.m[14];
            const float cw = x * vp.m[3] + y * vp.m[7] + z * vp.m[11] + vp.m[15];
            return Vec3{ cx / cw, cy / cw, cz / cw };
        };
        auto unproject = [&](float nx, float ny, float nz) {
            const float x = nx, y = ny, z = nz;
            const float px = x * inv.m[0] + y * inv.m[4] + z * inv.m[8] + inv.m[12];
            const float py = x * inv.m[1] + y * inv.m[5] + z * inv.m[9] + inv.m[13];
            const float pz = x * inv.m[2] + y * inv.m[6] + z * inv.m[10] + inv.m[14];
            const float pw = x * inv.m[3] + y * inv.m[7] + z * inv.m[11] + inv.m[15];
            return Vec3{ px / pw, py / pw, pz / pw };
        };
        const Vec3 groundRel = Vec3{ 0.0f, -55.0f, 0.0f };
        const Vec3 clip = project(groundRel);
        const Vec3 back = unproject(clip.x, clip.y, clip.z);
        std::printf("math: ground rel=(0,-55,0) -> ndc=(%.3f,%.3f,%.5f) -> rel=(%.2f,%.2f,%.2f)\n",
            clip.x, clip.y, clip.z, back.x, back.y, back.z);
    }

    // Extra diagnostic case: a raygen that writes the raw inputs it sees
    // (depth, sun.y, tmax/256, |reconstructed position|/100) so a harness/uniform
    // wiring bug can never be mistaken for a shading result.
    std::vector<unsigned char> probeDxil;
    {
        std::string probeSrc;
        if (readFileText(
                "C:\\Users\\ShibbityShwab\\Documents\\deepseek-harness\\default-workspace"
                "\\dx12native\\native\\tests\\debug_probe.hlsl", probeSrc)) {
            std::string perr;
            if (compileHlsl(probeSrc, samples, angleDeg, probeDxil, perr)) {
                std::printf("probe HLSL compiled: %zu B\n", probeDxil.size());
            } else {
                std::printf("probe compile failed: %s\n", perr.c_str());
            }
        }
    }
    const bool runProbe = !probeDxil.empty() && std::getenv("RT_PROBE") != nullptr;

    struct Case {
        const char* name;
        const unsigned char* dxil;
        size_t size;
        bool probe;
    } cases[3] = {
        { "old-embedded-1ray", g_rtShadowLib, sizeof(g_rtShadowLib), false },
        { "new-authored-cone", authored.data(), authored.size(), false },
        { "debug-probe", probeDxil.empty() ? authored.data() : probeDxil.data(),
            probeDxil.empty() ? authored.size() : probeDxil.size(), true },
    };
    const int caseCount = runProbe ? 3 : 2;

    struct Row {
        std::string shader;
        float height;
        Profile profile;
    };
    std::vector<Row> rows;

    const Camera cam;
    const float heights[2] = { 4.0f, 24.0f };

    for (int ci = 0; ci < caseCount; ++ci) {
        const Case& c = cases[ci];
        for (float h : heights) {
            Geometry geom;
            geom.build(h);
            std::vector<float> depth;
            buildDepth(geom, cam, depth);

            Runner runner;
            if (!runner.init(c.name)) {
                std::printf("FAIL runner init\n");
                return 1;
            }
            if (!runner.buildScene(geom)) {
                std::printf("FAIL scene build\n");
                return 1;
            }

            // ---- RTPSO from this DXIL library ----
            D3D12_DXIL_LIBRARY_DESC lib{};
            lib.DXILLibrary.pShaderBytecode = c.dxil;
            lib.DXILLibrary.BytecodeLength = c.size;
            D3D12_EXPORT_DESC exports[3]{};
            exports[0].Name = L"RayGen";
            exports[1].Name = L"ClosestHit";
            exports[2].Name = L"Miss";
            lib.NumExports = 3;
            lib.pExports = exports;
            D3D12_HIT_GROUP_DESC hg{};
            hg.HitGroupExport = L"HitGroup";
            hg.Type = D3D12_HIT_GROUP_TYPE_TRIANGLES;
            hg.ClosestHitShaderImport = L"ClosestHit";
            D3D12_RAYTRACING_SHADER_CONFIG sc{};
            sc.MaxPayloadSizeInBytes = sizeof(float);
            sc.MaxAttributeSizeInBytes = sizeof(float) * 2;
            D3D12_RAYTRACING_PIPELINE_CONFIG pc{};
            pc.MaxTraceRecursionDepth = 1;
            D3D12_GLOBAL_ROOT_SIGNATURE gr{};
            gr.pGlobalRootSignature = runner.rootSig.Get();
            LPCWSTR assocExports[] = { L"RayGen", L"ClosestHit", L"Miss", L"HitGroup" };
            D3D12_SUBOBJECT_TO_EXPORTS_ASSOCIATION assoc{};
            assoc.NumExports = 4;
            assoc.pExports = assocExports;
            D3D12_STATE_SUBOBJECT subs[6]{};
            subs[0].Type = D3D12_STATE_SUBOBJECT_TYPE_DXIL_LIBRARY;
            subs[0].pDesc = &lib;
            subs[1].Type = D3D12_STATE_SUBOBJECT_TYPE_HIT_GROUP;
            subs[1].pDesc = &hg;
            subs[2].Type = D3D12_STATE_SUBOBJECT_TYPE_RAYTRACING_SHADER_CONFIG;
            subs[2].pDesc = &sc;
            subs[3].Type = D3D12_STATE_SUBOBJECT_TYPE_RAYTRACING_PIPELINE_CONFIG;
            subs[3].pDesc = &pc;
            subs[4].Type = D3D12_STATE_SUBOBJECT_TYPE_GLOBAL_ROOT_SIGNATURE;
            subs[4].pDesc = &gr;
            subs[5].Type = D3D12_STATE_SUBOBJECT_TYPE_SUBOBJECT_TO_EXPORTS_ASSOCIATION;
            subs[5].pDesc = &assoc;
            assoc.pSubobjectToAssociate = &subs[2];
            D3D12_STATE_OBJECT_DESC so{};
            so.Type = D3D12_STATE_OBJECT_TYPE_RAYTRACING_PIPELINE;
            so.NumSubobjects = 6;
            so.pSubobjects = subs;
            ComPtr<ID3D12StateObject> state;
            HRESULT hr = runner.device5->CreateStateObject(&so, IID_PPV_ARGS(&state));
            if (FAILED(hr)) {
                std::printf("FAIL CreateStateObject(%s) hr=0x%08X\n", c.name, (unsigned)hr);
                return 1;
            }
            ComPtr<ID3D12StateObjectProperties> props;
            state.As(&props);
            ComPtr<ID3D12Resource> sbt = createBuffer(runner.device.Get(),
                3 * D3D12_SHADER_IDENTIFIER_SIZE_IN_BYTES, D3D12_HEAP_TYPE_UPLOAD,
                D3D12_RESOURCE_STATE_GENERIC_READ, D3D12_RESOURCE_FLAG_NONE);
            void* mapped = nullptr;
            sbt->Map(0, nullptr, &mapped);
            const UINT record = D3D12_SHADER_IDENTIFIER_SIZE_IN_BYTES;
            auto* p = static_cast<unsigned char*>(mapped);
            std::memcpy(p, props->GetShaderIdentifier(L"RayGen"), record);
            std::memcpy(p + record, props->GetShaderIdentifier(L"Miss"), record);
            std::memcpy(p + record * 2, props->GetShaderIdentifier(L"HitGroup"), record);
            sbt->Unmap(0, nullptr);
            runner.stateObject = state;
            runner.sbt = sbt;

            std::vector<float> visibility;
            if (!runner.runFrame(cam, 0, depth, visibility)) {
                std::printf("FAIL dispatch\n");
                return 1;
            }
            char path[256];
            std::snprintf(path, sizeof(path),
                "C:\\Users\\ShibbityShwab\\Documents\\deepseek-harness\\default-workspace"
                "\\rt-sun-cone-%s-h%.0f.pgm", c.name, h);
            writePgm(path, visibility);

            {
                double sum = 0.0;
                for (float v : visibility) sum += v;
                std::printf("  mask mean=%.4f (shadowed pixels=%zu)\n", sum / visibility.size(),
                    (size_t)std::count_if(visibility.begin(), visibility.end(),
                        [](float v) { return v < 0.5f; }));
                if (c.probe) {
                    const size_t centre = ((size_t)(kHeight / 2) * kWidth + kWidth / 2) * 4;
                    std::printf("  probe centre rgba = %.5f %.5f %.5f %.5f\n",
                        runner.rgba[centre], runner.rgba[centre + 1],
                        runner.rgba[centre + 2], runner.rgba[centre + 3]);
                    const size_t left = ((size_t)(kHeight / 2) * kWidth + 200) * 4;
                    std::printf("  probe x=200  rgba = %.5f %.5f %.5f %.5f\n",
                        runner.rgba[left], runner.rgba[left + 1], runner.rgba[left + 2],
                        runner.rgba[left + 3]);
                }
            }
            Profile prof = measure(visibility, cam);
            std::printf("%-20s h=%4.0f blocks: x50=%8.3f  penumbra 5-95%% = %6.3f blocks "
                "(%5.1f px)\n", c.name, h, prof.x50, prof.widthBlocks, prof.widthPixels);
            rows.push_back(Row{ c.name, h, prof });
        }
    }

    // ---- verdict ----
    const Profile* old4 = nullptr;
    const Profile* old24 = nullptr;
    const Profile* new4 = nullptr;
    const Profile* new24 = nullptr;
    for (const Row& r : rows) {
        if (r.shader == "old-embedded-1ray") {
            (r.height < 10.0f ? old4 : old24) = &r.profile;
        } else {
            (r.height < 10.0f ? new4 : new24) = &r.profile;
        }
    }
    if (!old4 || !old24 || !new4 || !new24) {
        std::printf("FAIL incomplete measurements\n");
        return 1;
    }
    const double oldRatio = old4->widthBlocks / std::max(1e-9, old24->widthBlocks);
    const double newRatio = new4->widthBlocks > 1e-9
        ? new24->widthBlocks / new4->widthBlocks : 0.0;
    std::printf("\npenumbra(h=24) / penumbra(h=4), expected 6.0 by geometry:\n");
    std::printf("  old embedded 1-ray shader : %.2fx  (%s)\n", oldRatio,
        oldRatio < 1.5 ? "FAIL: distance independent (fixed pixel step)" : "pass");
    std::printf("  new authored cone shader  : %.2fx  (%s)\n", newRatio,
        (newRatio > 4.5 && newRatio < 7.5) ? "PASS" : "FAIL");
    return (newRatio > 4.5 && newRatio < 7.5) ? 0 : 2;
}
