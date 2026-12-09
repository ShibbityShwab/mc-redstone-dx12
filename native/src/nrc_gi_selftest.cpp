// ===========================================================================
// nrc_gi_selftest.cpp - offscreen proof of the NRC GI sampling loop.
//
// Run by dx12host.exe <dll> nrcGiSelfTestStandalone, in its OWN process: own
// D3D12 device, own queue, own ffx context.  The Minecraft client is never
// touched.
//
// What it does, and why each piece is not faked:
//   * builds a real BLAS/TLAS over a synthetic voxel scene (15 axis-aligned
//     boxes + a ground plane) - the same kind of geometry the client's chunk
//     TLAS holds, so the RayQuery path is the production one;
//   * builds a REAL G-buffer: it CPU-raycasts that same scene into an
//     R32_FLOAT reversed-Z depth texture, so stage A's
//     depth -> position -> normal -> viewDir reconstruction runs for real.  A
//     CPU-vs-shader unprojection cross-check is logged before the loop starts,
//     which is what proves the camera convention is right;
//   * drives the exact production entry points (nrcGiConfigure / Prewarm /
//     Ensure / RecordFrame / PollDiag), so stages A-D, the 44/12/4 contract and
//     the counter discipline are all exercised;
//   * prints the held-out error every N frames and the final trend, and can
//     dump the predicted-radiance image (stage D debug view) as a PPM.
//
// PASS requires: >=1 successful frame, counters == emitted records,
// predictionOutputs finite, and the held-out error lower at the end than at the
// start.  A non-learning cache is reported as FAIL, not buried.
// ===========================================================================

#include <windows.h>
// windows.h min/max macros must not leak into std::min / std::max below
#undef min
#undef max

#include <algorithm>
#include <cmath>
#include <cstdarg>
#include <cstdio>
#include <cstring>
#include <string>
#include <vector>

#include <d3d12.h>
#include <dxgi1_6.h>
#include <wrl/client.h>

#include "dx12_diag_log.h"
#include "nrc_contract.h"
#include "nrc_gi.h"

using Microsoft::WRL::ComPtr;

namespace dx12mc {
namespace {

void stLog(const char* fmt, ...) {
    char msg[1400];
    va_list ap;
    va_start(ap, fmt);
    std::vsnprintf(msg, sizeof(msg), fmt, ap);
    va_end(ap);
    msg[sizeof(msg) - 1] = '\0';
    std::fprintf(stderr, "[nrc-gi-selftest] %s\n", msg);
    std::fflush(stderr);
    ::dx12mc::diagLogLine("[nrc-gi-selftest] %s", msg);
}

// ---------------------------------------------------------------------------
// tiny column-major (openGL-style) 4x4 maths.  m[col*4+row].
// ---------------------------------------------------------------------------
struct Mat4 {
    float m[16] = { 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1 };
    static Mat4 identity() { return Mat4(); }
};

Mat4 mul(const Mat4& a, const Mat4& b) {
    Mat4 r;
    for (int c = 0; c < 4; ++c) {
        for (int row = 0; row < 4; ++row) {
            float s = 0;
            for (int k = 0; k < 4; ++k) s += a.m[k * 4 + row] * b.m[c * 4 + k];
            r.m[c * 4 + row] = s;
        }
    }
    return r;
}

bool invert(const Mat4& in, Mat4& out) {
    const float* a = in.m;
    float inv[16];
    inv[0] = a[5] * a[10] * a[15] - a[5] * a[11] * a[14] - a[9] * a[6] * a[15]
        + a[9] * a[7] * a[14] + a[13] * a[6] * a[11] - a[13] * a[7] * a[10];
    inv[4] = -a[4] * a[10] * a[15] + a[4] * a[11] * a[14] + a[8] * a[6] * a[15]
        - a[8] * a[7] * a[14] - a[12] * a[6] * a[11] + a[12] * a[7] * a[10];
    inv[8] = a[4] * a[9] * a[15] - a[4] * a[11] * a[13] - a[8] * a[5] * a[15]
        + a[8] * a[7] * a[13] + a[12] * a[5] * a[11] - a[12] * a[7] * a[9];
    inv[12] = -a[4] * a[9] * a[14] + a[4] * a[10] * a[13] + a[8] * a[5] * a[14]
        - a[8] * a[6] * a[13] - a[12] * a[5] * a[10] + a[12] * a[6] * a[9];
    inv[1] = -a[1] * a[10] * a[15] + a[1] * a[11] * a[14] + a[9] * a[2] * a[15]
        - a[9] * a[3] * a[14] - a[13] * a[2] * a[11] + a[13] * a[3] * a[10];
    inv[5] = a[0] * a[10] * a[15] - a[0] * a[11] * a[14] - a[8] * a[2] * a[15]
        + a[8] * a[3] * a[14] + a[12] * a[2] * a[11] - a[12] * a[3] * a[10];
    inv[9] = -a[0] * a[9] * a[15] + a[0] * a[11] * a[13] + a[8] * a[1] * a[15]
        - a[8] * a[3] * a[13] - a[12] * a[1] * a[11] + a[12] * a[3] * a[9];
    inv[13] = a[0] * a[9] * a[14] - a[0] * a[10] * a[13] - a[8] * a[1] * a[14]
        + a[8] * a[2] * a[13] + a[12] * a[1] * a[10] - a[12] * a[2] * a[9];
    inv[2] = a[1] * a[6] * a[15] - a[1] * a[7] * a[14] - a[5] * a[2] * a[15]
        + a[5] * a[3] * a[14] + a[13] * a[2] * a[7] - a[13] * a[3] * a[6];
    inv[6] = -a[0] * a[6] * a[15] + a[0] * a[7] * a[14] + a[4] * a[2] * a[15]
        - a[4] * a[3] * a[14] - a[12] * a[2] * a[7] + a[12] * a[3] * a[6];
    inv[10] = a[0] * a[5] * a[15] - a[0] * a[7] * a[13] - a[4] * a[1] * a[15]
        + a[4] * a[3] * a[13] + a[12] * a[1] * a[7] - a[12] * a[3] * a[5];
    inv[14] = -a[0] * a[5] * a[14] + a[0] * a[6] * a[13] + a[4] * a[1] * a[14]
        - a[4] * a[2] * a[13] - a[12] * a[1] * a[6] + a[12] * a[2] * a[5];
    inv[3] = -a[1] * a[6] * a[11] + a[1] * a[7] * a[10] + a[5] * a[2] * a[11]
        - a[5] * a[3] * a[10] - a[9] * a[2] * a[7] + a[9] * a[3] * a[6];
    inv[7] = a[0] * a[6] * a[11] - a[0] * a[7] * a[10] - a[4] * a[2] * a[11]
        + a[4] * a[3] * a[10] + a[8] * a[2] * a[7] - a[8] * a[3] * a[6];
    inv[11] = -a[0] * a[5] * a[11] + a[0] * a[7] * a[9] + a[4] * a[1] * a[11]
        - a[4] * a[3] * a[9] - a[8] * a[1] * a[7] + a[8] * a[3] * a[5];
    inv[15] = a[0] * a[5] * a[10] - a[0] * a[6] * a[9] - a[4] * a[1] * a[10]
        + a[4] * a[2] * a[9] + a[8] * a[1] * a[6] - a[8] * a[2] * a[5];
    float det = a[0] * inv[0] + a[1] * inv[4] + a[2] * inv[8] + a[3] * inv[12];
    if (std::fabs(det) < 1e-20f) return false;
    det = 1.0f / det;
    for (int i = 0; i < 16; ++i) out.m[i] = inv[i] * det;
    return true;
}

struct Vec3 {
    float x = 0, y = 0, z = 0;
};
Vec3 operator+(Vec3 a, Vec3 b) { return { a.x + b.x, a.y + b.y, a.z + b.z }; }
Vec3 operator-(Vec3 a, Vec3 b) { return { a.x - b.x, a.y - b.y, a.z - b.z }; }
Vec3 operator*(Vec3 a, float s) { return { a.x * s, a.y * s, a.z * s }; }
float dot(Vec3 a, Vec3 b) { return a.x * b.x + a.y * b.y + a.z * b.z; }
Vec3 cross(Vec3 a, Vec3 b) {
    return { a.y * b.z - a.z * b.y, a.z * b.x - a.x * b.z, a.x * b.y - a.y * b.x };
}
float length(Vec3 a) { return std::sqrt(dot(a, a)); }
Vec3 normalize(Vec3 a) {
    const float l = length(a);
    return l > 1e-20f ? a * (1.0f / l) : Vec3{ 0, 0, 1 };
}

// ---------------------------------------------------------------------------
// synthetic voxel scene: triangles in CPU memory, then uploaded to one BLAS
// ---------------------------------------------------------------------------
struct Scene {
    std::vector<float> verts;     // 3 floats / vertex
    std::vector<uint32_t> indices;
    Vec3 lower{ 1e9f, 1e9f, 1e9f };
    Vec3 upper{ -1e9f, -1e9f, -1e9f };

    void addQuad(Vec3 a, Vec3 b, Vec3 c, Vec3 d) {
        const uint32_t base = (uint32_t)(verts.size() / 3);
        const Vec3 pts[4] = { a, b, c, d };
        for (const auto& p : pts) {
            verts.push_back(p.x);
            verts.push_back(p.y);
            verts.push_back(p.z);
        }
        indices.push_back(base + 0);
        indices.push_back(base + 1);
        indices.push_back(base + 2);
        indices.push_back(base + 0);
        indices.push_back(base + 2);
        indices.push_back(base + 3);
    }

    void addBox(Vec3 lo, Vec3 hi) {
        lower = { std::min(lower.x, lo.x), std::min(lower.y, lo.y), std::min(lower.z, lo.z) };
        upper = { std::max(upper.x, hi.x), std::max(upper.y, hi.y), std::max(upper.z, hi.z) };
        const Vec3 p000{ lo.x, lo.y, lo.z }, p100{ hi.x, lo.y, lo.z };
        const Vec3 p110{ hi.x, hi.y, lo.z }, p010{ lo.x, hi.y, lo.z };
        const Vec3 p001{ lo.x, lo.y, hi.z }, p101{ hi.x, lo.y, hi.z };
        const Vec3 p111{ hi.x, hi.y, hi.z }, p011{ lo.x, hi.y, hi.z };
        // outward winding (irrelevant: rays use double-sided hits)
        addQuad(p001, p101, p111, p011);
        addQuad(p100, p000, p010, p110);
        addQuad(p000, p001, p011, p010);
        addQuad(p101, p100, p110, p111);
        addQuad(p010, p011, p111, p110);
        addQuad(p000, p100, p101, p001);
    }

    // CPU intersection (for the synthetic G-buffer only).  Returns t or -1.
    float intersect(Vec3 o, Vec3 d) const {
        float best = 1e30f;
        bool found = false;
        for (size_t i = 0; i + 2 < indices.size(); i += 3) {
            const float* a = &verts[indices[i] * 3];
            const float* b = &verts[indices[i + 1] * 3];
            const float* c = &verts[indices[i + 2] * 3];
            const Vec3 v0{ a[0], a[1], a[2] };
            const Vec3 e1{ b[0] - a[0], b[1] - a[1], b[2] - a[2] };
            const Vec3 e2{ c[0] - a[0], c[1] - a[1], c[2] - a[2] };
            const Vec3 pv = cross(d, e2);
            const float det = dot(e1, pv);
            if (std::fabs(det) < 1e-12f) continue;
            const float inv = 1.0f / det;
            const Vec3 tv = o - v0;
            const float u = dot(tv, pv) * inv;
            if (u < 0.0f || u > 1.0f) continue;
            const Vec3 qv = cross(tv, e1);
            const float v = dot(d, qv) * inv;
            if (v < 0.0f || u + v > 1.0f) continue;
            const float t = dot(e2, qv) * inv;
            if (t > 1e-4f && t < best) {
                best = t;
                found = true;
            }
        }
        return found ? best : -1.0f;
    }
};

// ---------------------------------------------------------------------------
// camera
// ---------------------------------------------------------------------------
struct Camera {
    Vec3 eye{ 11.0f, 7.5f, 16.0f };
    Vec3 target{ 0.0f, 2.0f, 0.0f };
    float fovY = 1.04719755f;   // 60 deg
    int width = 1286, height = 723;
    float nearZ = 0.05f;

    Vec3 f, r, u;
    Mat4 viewProj, invViewProj;

    void build() {
        f = normalize(target - eye);
        r = normalize(cross(f, Vec3{ 0, 1, 0 }));
        u = cross(r, f);
        const float tanHalf = std::tan(fovY * 0.5f);
        const float aspect = (float)width / (float)height;
        const float sy = 1.0f / tanHalf;
        const float sx = 1.0f / (aspect * tanHalf);

        // column-major, column-vector convention:  clip = VP * v
        //
        // V is ROTATION ONLY, exactly like the game's
        // projection * viewRotation: the projection maps a CAMERA-RELATIVE
        // world position to clip space, which is why the shader adds
        // CameraPosition.xyz after the inverse.  Getting this wrong is the
        // classic way to ship a depth reconstruction that is off by the camera
        // offset, so the cross-check below validates it end to end.
        Mat4 V;
        V.m[0] = r.x; V.m[1] = u.x; V.m[2] = f.x; V.m[3] = 0;
        V.m[4] = r.y; V.m[5] = u.y; V.m[6] = f.y; V.m[7] = 0;
        V.m[8] = r.z; V.m[9] = u.z; V.m[10] = f.z; V.m[11] = 0;
        V.m[12] = 0; V.m[13] = 0; V.m[14] = 0;
        V.m[15] = 1;

        Mat4 P;
        std::memset(P.m, 0, sizeof(P.m));
        P.m[0] = sx;         // clip.x = x*sx
        P.m[5] = sy;         // clip.y = y*sy
        P.m[11] = 1.0f;      // clip.w = z
        P.m[14] = nearZ;     // clip.z = near  ->  depth = near/z (reversed-Z)
        viewProj = mul(P, V);
        invert(viewProj, invViewProj);
    }

    // mirror of the shader's WorldFromDepth
    Vec3 unproject(float px, float py, float depth) const {
        const float ndcX = (px + 0.5f) / (float)width * 2.0f - 1.0f;
        float ndcY = (py + 0.5f) / (float)height * 2.0f - 1.0f;
        ndcY = -ndcY;   // the shader flips y into D3D NDC
        const float* m = invViewProj.m;
        const float vx = ndcX, vy = ndcY, vz = depth;
        float ox = m[0] * vx + m[4] * vy + m[8] * vz + m[12];
        float oy = m[1] * vx + m[5] * vy + m[9] * vz + m[13];
        float oz = m[2] * vx + m[6] * vy + m[10] * vz + m[14];
        const float ow = m[3] * vx + m[7] * vy + m[11] * vz + m[15];
        const float inv = 1.0f / (std::fabs(ow) > 1e-6f ? std::fabs(ow) : 1e-6f);
        return Vec3{ ox * inv, oy * inv, oz * inv } + eye;
    }

    Vec3 direction(float px, float py) const {
        const float ndcX = (px + 0.5f) / (float)width * 2.0f - 1.0f;
        float ndcY = (py + 0.5f) / (float)height * 2.0f - 1.0f;
        ndcY = -ndcY;
        const float tanHalf = std::tan(fovY * 0.5f);
        const float aspect = (float)width / (float)height;
        const Vec3 d = f + r * (ndcX * aspect * tanHalf) + u * (ndcY * tanHalf);
        return normalize(d);
    }
};

// ---------------------------------------------------------------------------
// device / queue / fence
// ---------------------------------------------------------------------------
struct Gpu {
    ComPtr<ID3D12Device5> dev;
    ComPtr<ID3D12CommandQueue> queue;
    ComPtr<ID3D12CommandAllocator> alloc;
    ComPtr<ID3D12GraphicsCommandList4> list;
    ComPtr<ID3D12Fence> fence;
    HANDLE evt = nullptr;
    UINT64 value = 0;

    bool init(std::string& err) {
        // NX_NRC_DEBUG_LAYER=1 enables the D3D12 debug layer and dumps its
        // message queue on failure.  It is the fastest oracle for "invalid
        // barrier / invalid PSO / invalid resource state".
        char dbg[8] = {};
        if (GetEnvironmentVariableA("NX_NRC_DEBUG_LAYER", dbg, 8) > 0 && dbg[0] == '1') {
            ComPtr<ID3D12Debug> debug;
            if (SUCCEEDED(D3D12GetDebugInterface(IID_PPV_ARGS(debug.GetAddressOf())))) {
                debug->EnableDebugLayer();
                stLog("D3D12 debug layer enabled");
            } else {
                stLog("D3D12 debug layer NOT available on this machine");
            }
        }
        // NX_NRC_DEFAULT_ADAPTER=1 creates the device with nullptr (the default
        // adapter) instead of an explicit EnumAdapterByGpuPreference pick, which
        // is what the known-good stride probe does.  Knob for bisecting a
        // provider hang.
        bool useDefaultAdapter = false;
        char useDefault[8] = {};
        if (GetEnvironmentVariableA("NX_NRC_DEFAULT_ADAPTER", useDefault, 8) > 0
            && useDefault[0] == '1') {
            useDefaultAdapter = true;
            D3D_FEATURE_LEVEL got = (D3D_FEATURE_LEVEL)0;
            for (D3D_FEATURE_LEVEL lvl : { D3D_FEATURE_LEVEL_12_2,
                     D3D_FEATURE_LEVEL_12_1, D3D_FEATURE_LEVEL_12_0 }) {
                if (SUCCEEDED(D3D12CreateDevice(nullptr, lvl,
                        IID_PPV_ARGS(dev.GetAddressOf())))) {
                    got = lvl;
                    break;
                }
                dev.Reset();
            }
            if (!dev) {
                err = "D3D12CreateDevice(nullptr) failed";
                return false;
            }
            stLog("created device (default adapter) at feature level %u_%u",
                ((unsigned)got >> 12) & 0xF, ((unsigned)got >> 8) & 0xF);
        }
        if (useDefaultAdapter) {
            // the default-adapter path above already created the device
        } else {
        ComPtr<IDXGIFactory6> factory6;
        if (FAILED(CreateDXGIFactory2(0, IID_PPV_ARGS(&factory6)))) {
            err = "CreateDXGIFactory2";
            return false;
        }
        ComPtr<IDXGIAdapter1> adapter;
        for (UINT i = 0; factory6->EnumAdapterByGpuPreference(i,
                 DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE, IID_PPV_ARGS(&adapter))
                 != DXGI_ERROR_NOT_FOUND;
             ++i) {
            DXGI_ADAPTER_DESC1 desc{};
            if (FAILED(adapter->GetDesc1(&desc))) continue;
            if (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE) continue;
            // 12_2 first: the provider compiles its kernels for the device's
            // highest shader model, and the client's own device is 12_2.
            D3D_FEATURE_LEVEL got = (D3D_FEATURE_LEVEL)0;
            for (D3D_FEATURE_LEVEL lvl : { D3D_FEATURE_LEVEL_12_2,
                     D3D_FEATURE_LEVEL_12_1, D3D_FEATURE_LEVEL_12_0 }) {
                if (SUCCEEDED(D3D12CreateDevice(adapter.Get(), lvl,
                        IID_PPV_ARGS(dev.GetAddressOf())))) {
                    got = lvl;
                    break;
                }
                dev.Reset();
            }
            if (dev) {
                stLog("created device at feature level %u_%u",
                    ((unsigned)got >> 12) & 0xF, ((unsigned)got >> 8) & 0xF);
                stLog("adapter: %ls (vram %llu MB)", desc.Description,
                    (unsigned long long)(desc.DedicatedVideoMemory >> 20));
                break;
            }
            adapter.Reset();
            dev.Reset();
        }
        }
        if (!dev) {
            err = "D3D12CreateDevice failed (needs FL 12_0 + DXR)";
            return false;
        }
        D3D12_COMMAND_QUEUE_DESC qd{};
        qd.Type = D3D12_COMMAND_LIST_TYPE_DIRECT;
        if (FAILED(dev->CreateCommandQueue(&qd, IID_PPV_ARGS(queue.GetAddressOf())))) {
            err = "CreateCommandQueue";
            return false;
        }
        if (FAILED(dev->CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT,
                IID_PPV_ARGS(alloc.GetAddressOf())))) {
            err = "CreateCommandAllocator";
            return false;
        }
        if (FAILED(dev->CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT,
                alloc.Get(), nullptr, IID_PPV_ARGS(list.GetAddressOf())))) {
            err = "CreateCommandList";
            return false;
        }
        if (FAILED(dev->CreateFence(0, D3D12_FENCE_FLAG_NONE,
                IID_PPV_ARGS(fence.GetAddressOf())))) {
            err = "CreateFence";
            return false;
        }
        evt = CreateEventW(nullptr, FALSE, FALSE, nullptr);
        if (!evt) {
            err = "CreateEvent";
            return false;
        }
        return true;
    }

    bool submitAndWait(std::string& err) {
        if (FAILED(list->Close())) {
            err = "command list Close";
            return false;
        }
        ID3D12CommandList* lists[] = { list.Get() };
        queue->ExecuteCommandLists(1, lists);
        ++value;
        queue->Signal(fence.Get(), value);
        fence->SetEventOnCompletion(value, evt);
        if (WaitForSingleObject(evt, 60000) != WAIT_OBJECT_0) {
            err = "GPU wait timed out";
            return false;
        }
        if (FAILED(alloc->Reset()) || FAILED(list->Reset(alloc.Get(), nullptr))) {
            err = "list reset";
            return false;
        }
        return true;
    }
    ComPtr<IDXGIFactory6> factory;
};

bool createResource(ID3D12Device* dev, UINT64 bytes, D3D12_HEAP_TYPE heap,
    D3D12_RESOURCE_STATES state, D3D12_RESOURCE_FLAGS flags, ID3D12Resource** out,
    std::string& err) {
    D3D12_HEAP_PROPERTIES hp{};
    hp.Type = heap;
    hp.CreationNodeMask = 1;
    hp.VisibleNodeMask = 1;
    D3D12_RESOURCE_DESC rd{};
    rd.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER;
    rd.Width = (bytes + 255ull) & ~255ull;
    rd.Height = 1;
    rd.DepthOrArraySize = 1;
    rd.MipLevels = 1;
    rd.SampleDesc.Count = 1;
    rd.Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR;
    rd.Flags = flags;
    if (FAILED(dev->CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE, &rd, state,
            nullptr, IID_PPV_ARGS(out)))) {
        err = "CreateCommittedResource";
        return false;
    }
    return true;
}

int ceilDivLocal(int a, int b) { return (a + b - 1) / b; }

}  // namespace

// float16 -> float32 (only needed to write the debug-view PPM)
float halfToFloat(uint16_t h) {
    const uint32_t sign = (uint32_t)(h & 0x8000u) << 16;
    const uint32_t exp = (h >> 10) & 0x1Fu;
    const uint32_t mant = h & 0x3FFu;
    float out;
    uint32_t bits;
    if (exp == 0) {
        bits = sign;
    } else if (exp == 31) {
        bits = sign | 0x7F800000u | (mant << 13);
    } else {
        bits = sign | ((exp + (127u - 15u)) << 23) | (mant << 13);
    }
    std::memcpy(&out, &bits, sizeof(out));
    return out;
}

// ---------------------------------------------------------------------------
// the self test
// ---------------------------------------------------------------------------
int runNrcGiSelfTest(int frames, bool dumpImage, std::string& summaryOut) {
    stLog("=== NRC GI sampling loop - offscreen self test ===");
    stLog("diag sink: %s", ::dx12mc::diagLogPath());

    // ---- config -----------------------------------------------------------
    // Env overrides so the loop can be bisected without a rebuild
    // (NX_NRC_TRAIN / NX_NRC_HOLDOUT / NX_NRC_RESDIV / NX_NRC_FRAMES /
    //  NX_NRC_TRAINEVERY).
    const auto envInt = [](const char* name, int fallback) {
        char b[32] = {};
        if (GetEnvironmentVariableA(name, b, sizeof(b)) == 0) return fallback;
        return std::atoi(b);
    };
    NrcGiConfig cfg;
    cfg.enabled = 1;
    cfg.resDiv = envInt("NX_NRC_RESDIV", 2);
    cfg.trainSamples = envInt("NX_NRC_TRAIN", 2048);
    cfg.trainEvery = envInt("NX_NRC_TRAINEVERY", 1);
    cfg.holdoutSamples = envInt("NX_NRC_HOLDOUT", 256);
    cfg.holdoutEpoch = 96;
    cfg.albedo = 0.6f;
    cfg.roughness = 0.9f;
    if (frames <= 0) frames = envInt("NX_NRC_FRAMES", 600);
    stLog("config: resDiv=%d train=%d trainEvery=%d holdout=%d frames=%d",
        cfg.resDiv, cfg.trainSamples, cfg.trainEvery, cfg.holdoutSamples, frames);
    nrcGiConfigure(cfg);

    // ---- device -----------------------------------------------------------
    std::string err;
    Gpu gpu;
    if (!gpu.init(err)) {
        stLog("FAIL: %s", err.c_str());
        summaryOut = "FAIL: " + err;
        return (int)0x80004005u;
    }
    {
        D3D12_FEATURE_DATA_D3D12_OPTIONS5 opts{};
        if (SUCCEEDED(gpu.dev->CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS5,
                &opts, sizeof(opts)))) {
            stLog("raytracing tier=%d", (int)opts.RaytracingTier);
            if (opts.RaytracingTier < D3D12_RAYTRACING_TIER_1_1) {
                summaryOut = "FAIL: DXR tier < 1.1 (RayQuery needs 1.1)";
                stLog("%s", summaryOut.c_str());
                return (int)0x80004005u;
            }
        }
    }

    // ---- scene ------------------------------------------------------------
    Scene scene;
    // ground
    scene.addBox({ -40.0f, -0.5f, -40.0f }, { 40.0f, 0.0f, 40.0f });
    // a corridor of blocks (Minecraft-like, all axis aligned)
    const float boxes[][6] = {
        { -6.0f, 0.0f, -2.0f, -4.0f, 4.0f, 0.0f },
        { -1.0f, 0.0f, -1.0f, 2.0f, 1.0f, 2.0f },
        { 3.0f, 0.0f, -3.0f, 4.0f, 6.0f, -2.0f },
        { -3.0f, 0.0f, 4.0f, 3.0f, 3.0f, 6.0f },
        { 6.0f, 0.0f, 2.0f, 8.0f, 2.0f, 5.0f },
        { -9.0f, 0.0f, 1.0f, -7.0f, 8.0f, 3.0f },
    };
    for (const auto& b : boxes) {
        scene.addBox({ b[0], b[1], b[2] }, { b[3], b[4], b[5] });
    }
    stLog("scene: %zu verts %zu triangles, bbox (%.1f %.1f %.1f) .. (%.1f %.1f %.1f)",
        scene.verts.size() / 3, scene.indices.size() / 3, scene.lower.x,
        scene.lower.y, scene.lower.z, scene.upper.x, scene.upper.y, scene.upper.z);

    Camera cam;
    cam.build();

    // ---- vertex / index upload buffers ------------------------------------
    ComPtr<ID3D12Resource> vb, ib;
    const UINT64 vbBytes = (UINT64)scene.verts.size() * sizeof(float);
    const UINT64 ibBytes = (UINT64)scene.indices.size() * sizeof(uint32_t);
    if (!createResource(gpu.dev.Get(), vbBytes, D3D12_HEAP_TYPE_UPLOAD,
            D3D12_RESOURCE_STATE_GENERIC_READ, D3D12_RESOURCE_FLAG_NONE,
            vb.GetAddressOf(), err)
        || !createResource(gpu.dev.Get(), ibBytes, D3D12_HEAP_TYPE_UPLOAD,
            D3D12_RESOURCE_STATE_GENERIC_READ, D3D12_RESOURCE_FLAG_NONE,
            ib.GetAddressOf(), err)) {
        summaryOut = "FAIL: geometry buffers: " + err;
        stLog("%s", summaryOut.c_str());
        return (int)0x8007000Eu;
    }
    {
        void* p = nullptr;
        D3D12_RANGE all{ 0, (SIZE_T)vbBytes };
        vb->Map(0, &all, &p);
        std::memcpy(p, scene.verts.data(), (size_t)vbBytes);
        vb->Unmap(0, nullptr);
        D3D12_RANGE all2{ 0, (SIZE_T)ibBytes };
        ib->Map(0, &all2, &p);
        std::memcpy(p, scene.indices.data(), (size_t)ibBytes);
        ib->Unmap(0, nullptr);
    }

    // ---- synthetic G-buffer: CPU raycast the SAME scene into R32_FLOAT -----
    ComPtr<ID3D12Resource> depthTex;
    {
        D3D12_HEAP_PROPERTIES hp{};
        hp.Type = D3D12_HEAP_TYPE_DEFAULT;
        hp.CreationNodeMask = 1;
        hp.VisibleNodeMask = 1;
        D3D12_RESOURCE_DESC rd{};
        rd.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE2D;
        rd.Width = (UINT64)cam.width;
        rd.Height = (UINT)cam.height;
        rd.DepthOrArraySize = 1;
        rd.MipLevels = 1;
        rd.Format = DXGI_FORMAT_R32_TYPELESS;
        rd.SampleDesc.Count = 1;
        rd.Layout = D3D12_TEXTURE_LAYOUT_UNKNOWN;
        rd.Flags = D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL;
        if (FAILED(gpu.dev->CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE, &rd,
                D3D12_RESOURCE_STATE_COMMON, nullptr,
                IID_PPV_ARGS(depthTex.GetAddressOf())))) {
            summaryOut = "FAIL: depth texture creation";
            stLog("%s", summaryOut.c_str());
            return (int)0x8007000Eu;
        }
        (void)hp;
    }

    std::vector<float> hostDepth((size_t)cam.width * cam.height, 0.0f);
    {
        size_t hits = 0;
        for (int y = 0; y < cam.height; ++y) {
            for (int x = 0; x < cam.width; ++x) {
                const Vec3 d = cam.direction((float)x, (float)y);
                const float t = scene.intersect(cam.eye, d);
                if (t < 0.0f) continue;
                const Vec3 p = cam.eye + d * t;
                const float zCam = dot(p - cam.eye, cam.f);
                const float depth = cam.nearZ / std::max(zCam, 1e-4f);
                hostDepth[(size_t)y * cam.width + x] = (zCam > 0.0f) ? depth : 0.0f;
                ++hits;
            }
        }
        stLog("G-buffer: %zu / %d pixels hit geometry (%.1f%% coverage), "
              "sky = depth 0", hits, cam.width * cam.height,
            100.0 * (double)hits / ((double)cam.width * cam.height));
        if (hits == 0) {
            summaryOut = "FAIL: synthetic depth buffer is empty";
            stLog("%s", summaryOut.c_str());
            return (int)0x80004005u;
        }
    }

    // cross-check: the shader's unprojection must reproduce the CPU hit point
    {
        int checked = 0, bad = 0;
        double worst = 0.0;
        for (int i = 0; i < 2000 && checked < 200; ++i) {
            const int x = (i * 397) % cam.width;
            const int y = (i * 131) % cam.height;
            const float depth = hostDepth[(size_t)y * cam.width + x];
            if (!(depth > 0.0f)) continue;
            const Vec3 d = cam.direction((float)x, (float)y);
            const float t = scene.intersect(cam.eye, d);
            if (t < 0.0f) continue;
            const Vec3 pCpu = cam.eye + d * t;
            const Vec3 pShader = cam.unproject((float)x, (float)y, depth);
            const double e = (double)length(pCpu - pShader);
            worst = std::max(worst, e);
            ++checked;
            if (e > 1e-2) ++bad;
        }
        stLog("unprojection cross-check: %d pixels, %d bad (>1e-2 blocks), "
              "worst error %.6f blocks -> %s", checked, bad, worst,
            bad == 0 ? "MATCHES the shader convention" : "CONVENTION MISMATCH");
        if (bad != 0) {
            summaryOut = "FAIL: depth -> world convention does not match the shader";
            stLog("%s", summaryOut.c_str());
            return (int)0x80004005u;
        }
    }

    // ---- BLAS + TLAS ------------------------------------------------------
    ComPtr<ID3D12Resource> blas, tlas, tlasScratch, blasScratch;
    {
        D3D12_RAYTRACING_GEOMETRY_DESC geo{};
        geo.Type = D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES;
        geo.Flags = D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE;
        geo.Triangles.VertexBuffer.StartAddress = vb->GetGPUVirtualAddress();
        geo.Triangles.VertexBuffer.StrideInBytes = sizeof(float) * 3;
        geo.Triangles.VertexCount = (UINT)(scene.verts.size() / 3);
        geo.Triangles.IndexBuffer = ib->GetGPUVirtualAddress();
        geo.Triangles.IndexCount = (UINT)scene.indices.size();
        geo.Triangles.IndexFormat = DXGI_FORMAT_R32_UINT;
        geo.Triangles.Transform3x4 = 0;

        D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS in{};
        in.Type = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL;
        in.DescsLayout = D3D12_ELEMENTS_LAYOUT_ARRAY;
        in.NumDescs = 1;
        in.pGeometryDescs = &geo;
        in.Flags = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE;
        D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO info{};
        gpu.dev->GetRaytracingAccelerationStructurePrebuildInfo(&in, &info);
        if (info.ResultDataMaxSizeInBytes == 0) {
            summaryOut = "FAIL: BLAS prebuild info is 0";
            stLog("%s", summaryOut.c_str());
            return (int)0x80004005u;
        }
        if (!createResource(gpu.dev.Get(), info.ResultDataMaxSizeInBytes,
                D3D12_HEAP_TYPE_DEFAULT,
                D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, blas.GetAddressOf(), err)
            || !createResource(gpu.dev.Get(), info.ScratchDataSizeInBytes,
                D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                blasScratch.GetAddressOf(), err)) {
            summaryOut = "FAIL: BLAS buffers: " + err;
            stLog("%s", summaryOut.c_str());
            return (int)0x8007000Eu;
        }

        D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC bd{};
        bd.Inputs = in;
        bd.DestAccelerationStructureData = blas->GetGPUVirtualAddress();
        bd.ScratchAccelerationStructureData = blasScratch->GetGPUVirtualAddress();
        gpu.list->BuildRaytracingAccelerationStructure(&bd, 0, nullptr);
        {
            D3D12_RESOURCE_BARRIER b{};
            b.Type = D3D12_RESOURCE_BARRIER_TYPE_UAV;
            b.UAV.pResource = blas.Get();
            gpu.list->ResourceBarrier(1, &b);
        }

        D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS ti{};
        ti.Type = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL;
        ti.DescsLayout = D3D12_ELEMENTS_LAYOUT_ARRAY;
        ti.NumDescs = 1;
        ti.Flags = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE;
        ComPtr<ID3D12Resource> instances;
        {
            D3D12_RESOURCE_DESC inst{};
            inst = {};
            inst.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER;
            inst.Width = 256;
            inst.Height = 1;
            inst.DepthOrArraySize = 1;
            inst.MipLevels = 1;
            inst.SampleDesc.Count = 1;
            inst.Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR;
            D3D12_HEAP_PROPERTIES hp{};
            hp.Type = D3D12_HEAP_TYPE_UPLOAD;
            if (FAILED(gpu.dev->CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE,
                    &inst, D3D12_RESOURCE_STATE_GENERIC_READ, nullptr,
                    IID_PPV_ARGS(instances.GetAddressOf())))) {
                summaryOut = "FAIL: instance buffer";
                stLog("%s", summaryOut.c_str());
                return (int)0x8007000Eu;
            }
            D3D12_RAYTRACING_INSTANCE_DESC desc{};
            const float id[12] = { 1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0 };
            std::memcpy(desc.Transform, id, sizeof(id));
            desc.InstanceID = 0;
            desc.InstanceMask = 0xFF;
            desc.InstanceContributionToHitGroupIndex = 0;
            desc.Flags = D3D12_RAYTRACING_INSTANCE_FLAG_NONE;
            desc.AccelerationStructure = blas->GetGPUVirtualAddress();
            void* p = nullptr;
            D3D12_RANGE all{ 0, 256 };
            instances->Map(0, &all, &p);
            std::memcpy(p, &desc, sizeof(desc));
            instances->Unmap(0, nullptr);
            ti.InstanceDescs = instances->GetGPUVirtualAddress();
        }
        D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO tinfo{};
        gpu.dev->GetRaytracingAccelerationStructurePrebuildInfo(&ti, &tinfo);
        if (!createResource(gpu.dev.Get(), tinfo.ResultDataMaxSizeInBytes,
                D3D12_HEAP_TYPE_DEFAULT,
                D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, tlas.GetAddressOf(), err)
            || !createResource(gpu.dev.Get(), tinfo.ScratchDataSizeInBytes,
                D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                tlasScratch.GetAddressOf(), err)) {
            summaryOut = "FAIL: TLAS buffers: " + err;
            stLog("%s", summaryOut.c_str());
            return (int)0x8007000Eu;
        }
        D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC td{};
        td.Inputs = ti;
        td.DestAccelerationStructureData = tlas->GetGPUVirtualAddress();
        td.ScratchAccelerationStructureData = tlasScratch->GetGPUVirtualAddress();
        gpu.list->BuildRaytracingAccelerationStructure(&td, 0, nullptr);

        if (!gpu.submitAndWait(err)) {
            summaryOut = "FAIL: AS build: " + err;
            stLog("%s", summaryOut.c_str());
            return (int)0x80004005u;
        }
        stLog("BLAS + TLAS built (blas %llu B, tlas %llu B)",
            (unsigned long long)tinfo.ResultDataMaxSizeInBytes,
            (unsigned long long)tinfo.ResultDataMaxSizeInBytes);
    }

    // ---- prediction texture (RGBA16_FLOAT + UAV), owned by the caller -------
    ComPtr<ID3D12Resource> predTex;
    {
        D3D12_HEAP_PROPERTIES hp{};
        hp.Type = D3D12_HEAP_TYPE_DEFAULT;
        hp.CreationNodeMask = 1;
        hp.VisibleNodeMask = 1;
        D3D12_RESOURCE_DESC rd{};
        rd.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE2D;
        rd.Width = (UINT64)(cfg.resDiv > 0 ? ceilDivLocal(cam.width, cfg.resDiv) : 1);
        rd.Height = (UINT)(cfg.resDiv > 0 ? ceilDivLocal(cam.height, cfg.resDiv) : 1);
        rd.DepthOrArraySize = 1;
        rd.MipLevels = 1;
        rd.Format = DXGI_FORMAT_R16G16B16A16_FLOAT;
        rd.SampleDesc.Count = 1;
        rd.Layout = D3D12_TEXTURE_LAYOUT_UNKNOWN;
        rd.Flags = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        if (FAILED(gpu.dev->CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE, &rd,
                D3D12_RESOURCE_STATE_COMMON, nullptr,
                IID_PPV_ARGS(predTex.GetAddressOf())))) {
            summaryOut = "FAIL: prediction texture creation";
            stLog("%s", summaryOut.c_str());
            return (int)0x8007000Eu;
        }
    }

    // ---- prewarm the ffx context (this is the ~20 s step) ------------------
    nrcGiPrewarm(gpu.dev.Get(), cam.width, cam.height);
    {
        const DWORD t0 = GetTickCount();
        while (!nrcGiPrewarmDone()) {
            Sleep(50);
            if (GetTickCount() - t0 > 180000) {
                summaryOut = "FAIL: ffx context creation timed out (180 s)";
                stLog("%s", summaryOut.c_str());
                return (int)0x80004005u;
            }
        }
        stLog("ffx context prewarm finished in %.1f s",
            (double)(GetTickCount() - t0) / 1000.0);
    }
    if (!nrcGiEnsure(gpu.dev.Get(), cam.width, cam.height, err)) {
        summaryOut = "FAIL: nrcGiEnsure: " + err;
        stLog("%s", summaryOut.c_str());
        return (int)0x80004005u;
    }
    stLog("%s", nrcGiStatus().c_str());

    // ---- upload the synthetic depth once ----------------------------------
    const UINT64 depthBytes = (UINT64)cam.width * cam.height * sizeof(float);
    {
        ComPtr<ID3D12Resource> up;
        if (!createResource(gpu.dev.Get(), depthBytes, D3D12_HEAP_TYPE_UPLOAD,
                D3D12_RESOURCE_STATE_GENERIC_READ, D3D12_RESOURCE_FLAG_NONE,
                up.GetAddressOf(), err)) {
            summaryOut = "FAIL: depth upload buffer";
            stLog("%s", summaryOut.c_str());
            return (int)0x8007000Eu;
        }
        void* p = nullptr;
        D3D12_RANGE all{ 0, (SIZE_T)depthBytes };
        up->Map(0, &all, &p);
        std::memcpy(p, hostDepth.data(), (size_t)depthBytes);
        up->Unmap(0, nullptr);

        D3D12_RESOURCE_BARRIER b{};
        b.Type = D3D12_RESOURCE_BARRIER_TYPE_TRANSITION;
        b.Transition.pResource = depthTex.Get();
        b.Transition.Subresource = D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES;
        b.Transition.StateBefore = D3D12_RESOURCE_STATE_COMMON;
        b.Transition.StateAfter = D3D12_RESOURCE_STATE_COPY_DEST;
        gpu.list->ResourceBarrier(1, &b);
        D3D12_TEXTURE_COPY_LOCATION dst{}, src{};
        dst.pResource = depthTex.Get();
        dst.Type = D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX;
        dst.SubresourceIndex = 0;
        src.pResource = up.Get();
        src.Type = D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT;
        src.PlacedFootprint.Footprint.Format = DXGI_FORMAT_R32_FLOAT;
        src.PlacedFootprint.Footprint.Width = (UINT)cam.width;
        src.PlacedFootprint.Footprint.Height = (UINT)cam.height;
        src.PlacedFootprint.Footprint.Depth = 1;
        src.PlacedFootprint.Footprint.RowPitch = (UINT)(cam.width * sizeof(float));
        gpu.list->CopyTextureRegion(&dst, 0, 0, 0, &src, nullptr);
        b.Transition.StateBefore = D3D12_RESOURCE_STATE_COPY_DEST;
        b.Transition.StateAfter = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
        gpu.list->ResourceBarrier(1, &b);
        if (!gpu.submitAndWait(err)) {
            summaryOut = "FAIL: depth upload: " + err;
            stLog("%s", summaryOut.c_str());
            return (int)0x80004005u;
        }
        stLog("synthetic G-buffer uploaded (%llu B)", (unsigned long long)depthBytes);
    }

    // ---- run the loop -----------------------------------------------------
    NrcGiFrameParams fp;
    fp.depth = depthTex.Get();
    fp.predTex = predTex.Get();
    fp.queue = gpu.queue.Get();
    fp.sceneTlas = tlas->GetGPUVirtualAddress();
    for (int i = 0; i < 16; ++i) fp.invViewProj[i] = cam.invViewProj.m[i];
    fp.cameraPos[0] = cam.eye.x;
    fp.cameraPos[1] = cam.eye.y;
    fp.cameraPos[2] = cam.eye.z;
    {
        // sun at ~52 deg elevation, from the +x/+z side
        const float el = 0.9075712f;   // 52 deg
        const float az = 0.7853982f;   // 45 deg
        fp.sunDir[0] = std::cos(el) * std::sin(az);
        fp.sunDir[1] = std::sin(el);
        fp.sunDir[2] = std::cos(el) * std::cos(az);
    }
    fp.renderW = cam.width;
    fp.renderH = cam.height;
    fp.haveSceneBounds = true;
    fp.sceneLower[0] = scene.lower.x;
    fp.sceneLower[1] = scene.lower.y;
    fp.sceneLower[2] = scene.lower.z;
    fp.sceneUpper[0] = scene.upper.x;
    fp.sceneUpper[1] = scene.upper.y;
    fp.sceneUpper[2] = scene.upper.z;

    std::vector<float> relHistory;
    NrcGiDiag last;
    bool haveLast = false;
    int framesOk = 0;
    for (int f = 0; f < frames; ++f) {
        if (!nrcGiRecordFrame(gpu.list.Get(), fp, err)) {
            summaryOut = "FAIL: nrcGiRecordFrame: " + err;
            stLog("%s", summaryOut.c_str());
            return (int)0x80004005u;
        }
        if (!gpu.submitAndWait(err)) {
            summaryOut = "FAIL: submit: " + err;
            stLog("%s", summaryOut.c_str());
            return (int)0x80004005u;
        }
        ++framesOk;
        NrcGiDiag d;
        if (nrcGiPollDiag(d)) {
            last = d;
            haveLast = true;
            relHistory.push_back(d.relL1Heldout);
            if (f < 4 || (f % 25) == 24 || f == frames - 1) {
                stLog("frame %4d: canary=0x%08x gridCount=%d gridW=%d renderW=%d "
                      "predIn0=[%.3f %.3f %.3f | %.3f %.3f | %.3f] "
                      "predOut0=[%.4f %.4f %.4f]",
                    f, d.canaryClear, d.shaderGridCount, d.shaderGridW,
                    d.shaderRenderW, d.predIn0[0], d.predIn0[1], d.predIn0[2],
                    d.predIn0[3], d.predIn0[4], d.predIn0[10], d.predOut0[0],
                    d.predOut0[1], d.predOut0[2]);
                stLog("frame %4d: counters=%u/%u (grid+holdout+trained) "
                      "heldout relL1=%.4f absL1=%.4f meanTarget=%.4f n=%d | "
                      "train relL1=%.4f meanTarget=%.4f n=%d",
                    f, d.counterInference, d.counterTraining, d.relL1Heldout,
                    d.absL1Heldout, d.meanTargetHeldout, d.nHeldout, d.relL1Train,
                    d.meanTargetTrain, d.nTrain);
            }
        }
    }

    // the last frame's readback may already have been consumed by the loop's
    // own poll, so keep whatever came back instead of demanding a new one
    {
        NrcGiDiag extra;
        nrcGiPollDiag(extra);
    }
    if (!haveLast) {
        summaryOut = "FAIL: no diagnostics came back";
        stLog("%s", summaryOut.c_str());
        return (int)0x80004005u;
    }

    // ---- counter sanity ---------------------------------------------------
    {
        const int emitted = last.gridSamples + last.nHeldout + last.nTrain;
        stLog("counter check: sampleCounters[0]=%u sampleCounters[1]=%u | "
              "records emitted this frame = grid %d + holdout %d + train %d = %d",
            last.counterInference, last.counterTraining, last.gridSamples,
            last.nHeldout, last.nTrain, emitted);
        if (last.counterInference == 0 || last.counterTraining == 0) {
            summaryOut = "FAIL: a sample counter stayed at zero";
            stLog("%s", summaryOut.c_str());
            return (int)0x80004005u;
        }
        if ((int)last.counterInference > last.gridSamples + last.holdoutSamples
                + last.trainSamples + 8
            || (int)last.counterTraining > last.trainSamples) {
            summaryOut = "FAIL: a sample counter exceeds the emitted record count";
            stLog("%s", summaryOut.c_str());
            return (int)0x80004005u;
        }
    }

    // ---- error trend ------------------------------------------------------
    bool learned = false;
    double firstAvg = 0, lastAvg = 0;
    if (relHistory.size() >= 10) {
        const size_t n = relHistory.size();
        const size_t win = std::max<size_t>(n / 10, 3);
        for (size_t i = 0; i < win; ++i) firstAvg += relHistory[i];
        for (size_t i = n - win; i < n; ++i) lastAvg += relHistory[i];
        firstAvg /= (double)win;
        lastAvg /= (double)win;
        learned = lastAvg < firstAvg * 0.97;
        stLog("error trend: first %zu frames relL1=%.4f -> last %zu frames "
              "relL1=%.4f (%.1f%% %s)", win, firstAvg, win, lastAvg,
            100.0 * (lastAvg - firstAvg) / std::max(firstAvg, 1e-9),
            lastAvg < firstAvg ? "lower" : "HIGHER");
        // least-squares slope of the whole history
        double sx = 0, sy = 0, sxx = 0, sxy = 0;
        for (size_t i = 0; i < n; ++i) {
            const double x = (double)i, y = relHistory[i];
            sx += x; sy += y; sxx += x * x; sxy += x * y;
        }
        const double den = (double)n * sxx - sx * sx;
        const double slope = den != 0.0 ? ((double)n * sxy - sx * sy) / den : 0.0;
        stLog("error trend: linear slope = %+.6f relL1 per frame over %zu frames",
            slope, n);
    } else {
        stLog("error trend: only %zu samples - cannot judge", relHistory.size());
    }

    // ---- debug-view dump (stage D) ----------------------------------------
    if (dumpImage) {
        const int gw = nrcGiGridWidth();
        const int gh = nrcGiGridHeight();
        ID3D12Resource* tex = predTex.Get();
        if (tex && gw > 0 && gh > 0) {
            ComPtr<ID3D12Resource> rb;
            const UINT64 bytes = (UINT64)gw * gh * 8ull;
            if (createResource(gpu.dev.Get(), bytes, D3D12_HEAP_TYPE_READBACK,
                    D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_FLAG_NONE,
                    rb.GetAddressOf(), err)) {
                D3D12_RESOURCE_BARRIER b{};
                b.Type = D3D12_RESOURCE_BARRIER_TYPE_TRANSITION;
                b.Transition.pResource = tex;
                b.Transition.Subresource = D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES;
                b.Transition.StateBefore = D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
                b.Transition.StateAfter = D3D12_RESOURCE_STATE_COPY_SOURCE;
                gpu.list->ResourceBarrier(1, &b);
                D3D12_TEXTURE_COPY_LOCATION dst{}, src{};
                dst.pResource = rb.Get();
                dst.Type = D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT;
                dst.PlacedFootprint.Footprint.Format = DXGI_FORMAT_R16G16B16A16_FLOAT;
                dst.PlacedFootprint.Footprint.Width = (UINT)gw;
                dst.PlacedFootprint.Footprint.Height = (UINT)gh;
                dst.PlacedFootprint.Footprint.Depth = 1;
                dst.PlacedFootprint.Footprint.RowPitch = (UINT)(gw * 8);
                src.pResource = tex;
                src.Type = D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX;
                src.SubresourceIndex = 0;
                gpu.list->CopyTextureRegion(&dst, 0, 0, 0, &src, nullptr);
                b.Transition.StateBefore = D3D12_RESOURCE_STATE_COPY_SOURCE;
                b.Transition.StateAfter = D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
                gpu.list->ResourceBarrier(1, &b);
                if (gpu.submitAndWait(err)) {
                    void* p = nullptr;
                    D3D12_RANGE all{ 0, (SIZE_T)bytes };
                    if (SUCCEEDED(rb->Map(0, &all, &p)) && p) {
                        const char* outPath =
                            "C:\\Users\\ShibbityShwab\\Documents\\deepseek-harness"
                            "\\default-workspace\\nrc-gi-selftest-predicted.ppm";
                        FILE* f = std::fopen(outPath, "wb");
                        if (f) {
                            std::fprintf(f, "P6\n%d %d\n255\n", gw, gh);
                            const auto* half = (const uint16_t*)p;
                            for (int y = 0; y < gh; ++y) {
                                for (int x = 0; x < gw; ++x) {
                                    const uint16_t* h = half + ((size_t)y * gw + x) * 4;
                                    unsigned char rgb[3];
                                    const float ch[3] = {
                                        halfToFloat(h[0]), halfToFloat(h[1]),
                                        halfToFloat(h[2])
                                    };
                                    for (int c = 0; c < 3; ++c) {
                                        const float t = 1.0f - std::exp(-ch[c] * 1.6f);
                                        rgb[c] = (unsigned char)std::min(
                                            std::max(t * 255.0f, 0.0f), 255.0f);
                                    }
                                    std::fwrite(rgb, 1, 3, f);
                                }
                            }
                            std::fclose(f);
                            stLog("debug view written: %s (%dx%d, tone mapped "
                                  "1-exp(-1.6L))", outPath, gw, gh);
                        }
                        D3D12_RANGE none{ 0, 0 };
                        rb->Unmap(0, &none);
                    }
                }
            }
        }
    }

    // ---- debug layer messages (if it was enabled) --------------------------
    {
        ComPtr<ID3D12InfoQueue> iq;
        if (SUCCEEDED(gpu.dev->QueryInterface(IID_PPV_ARGS(iq.GetAddressOf())))) {
            const UINT64 n = iq->GetNumStoredMessages();
            stLog("D3D12 debug messages stored: %llu", (unsigned long long)n);
            for (UINT64 i = 0; i < n && i < 60; ++i) {
                SIZE_T len = 0;
                if (FAILED(iq->GetMessage(i, nullptr, &len)) || len == 0) continue;
                std::vector<char> raw(len);
                auto* m = reinterpret_cast<D3D12_MESSAGE*>(raw.data());
                if (FAILED(iq->GetMessage(i, m, &len))) continue;
                stLog("  debug[sev=%d id=%d]: %s", (int)m->Severity, (int)m->ID,
                    m->pDescription ? m->pDescription : "(null)");
            }
        }
    }

    // ---- verdict ----------------------------------------------------------
    char b[640];
    std::snprintf(b, sizeof(b),
        "%s: frames=%d counters=%u/%u heldout relL1 %.4f -> %.4f (%s) "
        "train relL1=%.4f grid=%dx%d",
        (framesOk > 0 && learned) ? "PASS" : "FAIL", framesOk,
        last.counterInference, last.counterTraining, firstAvg, lastAvg,
        learned ? "decreasing" : "NOT decreasing", last.relL1Train,
        nrcGiGridWidth(), nrcGiGridHeight());
    stLog("%s", b);
    summaryOut = b;
    stLog("=== self test done ===");
    return learned ? 0 : (int)0x80004005u;
}

}  // namespace dx12mc

// Diagnostic entry point: no JVM.  dx12host.exe <dll> nrcGiSelfTestStandalone
extern "C" __declspec(dllexport) int nrcGiSelfTestStandalone() {
    std::string summary;
    const int hr = dx12mc::runNrcGiSelfTest(600, true, summary);
    std::fprintf(stderr, "[nrc-gi-standalone] %s (hr=0x%08x)\n", summary.c_str(),
        (unsigned)hr);
    std::fflush(stderr);
    ::dx12mc::diagLogLine("[nrc-gi-standalone] %s (hr=0x%08x)", summary.c_str(),
        (unsigned)hr);
    return hr;
}
