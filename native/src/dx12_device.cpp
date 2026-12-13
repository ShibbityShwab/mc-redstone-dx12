#include "dx12_device.h"
#include "dx12_diag_log.h"
#include "dx12_hdr.h"
#include "dx12_blit_shaders.h"
#include "dx12_rt_scene.h"
#include "ngx_dlss.h"
#include "ngx_dlss_render.h"

#include <dxgi.h>
#include <dxgidebug.h>

#include <cstdio>
#include <cstdarg>
#include <cstdlib>
#include <cstring>
#include <cmath>
#include <memory>
#include <sstream>
#include <string>
#include <vector>
#include <atomic>
#include <chrono>
#include <condition_variable>
#include <mutex>
#include <thread>

namespace dx12mc {

Dx12Surface* gActiveSurface = nullptr;  // P18：当前 active surface（渲染线程单例）

namespace {

DeviceContext gCtx;

// ---------------------------------------------------------------------------
// ERROR 538 归因：D3D12 对象调试名。
//
// 调试层的资源状态/描述符消息只打印对象名；未命名的对象显示
//   (0x...:'Unnamed ID3D12Resource Object') / 'Unnamed ID3D12GraphicsCommandList Object'
// 归因不到具体资源。538（RTV 资源处于 0xC0 SRV 状态）之前就是这样无从下手。
// 仅在调试层真正启用时命名（无层会话里 SetName 没有观察者；每帧新建的 staging
// buffer / 命令列表也不该为它付字符串格式化的成本）。
// ---------------------------------------------------------------------------
bool gDebugObjectNames = false;
// 指针 -> 名字镜像（本 SDK 的 ID3D12Object 没有 GetName；见 setDebugNameUtf8）。
std::mutex gDebugNameMtx;
std::unordered_map<const void*, std::string> gDebugNames;
// 538 归因：资源序号（名字里带序号，dll-diag.log 里可用同一个序号查创建/绑定记录）。
std::atomic<unsigned long long> gTextureSerial{0};
std::atomic<unsigned long long> gBufferSerial{0};

void setDebugNameUtf8(ID3D12Object* obj, const char* fmt, ...) {
    if (!gDebugObjectNames || !obj) return;
    char narrow[256];
    va_list ap;
    va_start(ap, fmt);
    std::vsnprintf(narrow, sizeof(narrow), fmt, ap);
    va_end(ap);
    wchar_t wide[256];
    const int n = ::MultiByteToWideChar(CP_UTF8, 0, narrow, -1, wide,
        (int)(sizeof(wide) / sizeof(wide[0])));
    if (n > 0) obj->SetName(wide);
    // 本 SDK 的 ID3D12Object 没有 GetName()，为了在诊断日志里回读名字，自己留一份
    // 指针->名字的镜像（只在调试层会话里增长，对象销毁时留下的条目无害：地址复用
    // 时会被新名字覆盖）。
    {
        std::lock_guard<std::mutex> lk(gDebugNameMtx);
        gDebugNames[(const void*)obj] = narrow;
    }
}

// 读回调试名（538 归因日志里用；未命名时返回 "(unnamed)"）。
std::string objectDebugName(ID3D12Object* obj) {
    if (!obj) return "(null)";
    std::lock_guard<std::mutex> lk(gDebugNameMtx);
    auto it = gDebugNames.find((const void*)obj);
    if (it == gDebugNames.end()) return "(unnamed)";
    return it->second;
}

// ERROR 538 root-cause tracing: ordered pass/barrier flow.
// Env-gated (DX12_DBG_PASSFLOW=1) and only meaningful in a debug-layer session;
// the 538 message alone says "RTV resource was in 0xC0 at draw" but not *which*
// ordered API calls put it there. This trace logs, in program order, list begin /
// pass begin / tracked state / barrier / pass end so the offending sequence can be
// reconstructed. Volume: a handful of lines per render pass (debug sessions only).
bool passFlowEnabled() {
    static const bool sOn = []() {
        const char* v = std::getenv("DX12_DBG_PASSFLOW");
        return v && v[0] == '1';
    }();
    return sOn;
}

// P6：延迟销毁（官方 queueForDestroy 语义）。D3D12 资源若被一个"打开但
// 未提交"的命令列表引用（如共享渲染 encoder 长时间打开期间 vanilla 临时
// 创建并 close 的 staging buffer），立即释放会在 Close 时报 E_INVALIDARG
// （"was deleted prior to closing the command list"）。因此 destroyObject
// 只登记到 pending，等所有打开的命令列表都提交完成（submit 同步等待后）
// 才统一 delete。
// P46 fix：待删对象 + 其"必须已完成的 queue fence 值"。
// 仅凭"没有打开的命令列表"就判定可释放是**不够的**：命令列表可以已经 Close
// 并 ExecuteCommandLists 提交，但仍在 GPU 上飞行（三帧飞行）。此时 Release
// 底层 ID3D12Resource 会被调试层判定为 CORRUPTION：
//   ID3D12Resource3::<final-release>: CORRUPTION: An ID3D12Resource object
//   (...) is referenced by GPU operations in-flight on Command Queue (...)
// → RaiseException(0x0000087D) → 无调试器时进程终止（本次实测崩溃根因）。
// 现在每个对象登记释放门槛，flush 时只释放 gCtx.queueFence 已完成到该值的
// 条目，未满足的留到后续帧，不阻塞渲染线程。
struct PendingDelete {
    Dx12Object* obj;
    UINT64 requiredFence;
};
std::vector<PendingDelete> gPendingDeletes;
int gOpenListCount = 0;  // 当前打开（已 begin 未提交）的命令列表数

// P47 fix（#921 CORRUPTION 根因）：destroyObject 发生时若仍有**打开**的命令列表
// （gOpenListCount>0），该对象可能被这条"尚未提交"的列表引用，而它的提交时刻
// 未知——可能远在若干帧之后（queue fence 值高得多）。此时用 destroy 当下的
// queueFenceValue 作为门槛必然偏低。
// 实测场景：加载期存在一条长期保持打开的共享列表，装载尾声才一次性
// Close→Execute 提交（qf=54）；而在此期间被 destroy 的 12381 个对象记录的
// requiredFence 全部 ≤53，于是 flush 在 gpuDone=53 时把这批资源 final-release，
// 而引用它们的 qf=54 提交仍在 GPU 在飞 → 调试层 #921 CORRUPTION → RaiseException。
// 解决办法：这类对象先登记"阻塞哨兵值"，直到所有打开列表都已提交
// （flush 时 gOpenListCount 归零）才回填真实门槛（见 flushPendingDeletes）。
const UINT64 kFenceBlockedByOpenList = UINT64_MAX;

// P44 诊断：flushPendingDeletes 崩溃定位用。崩溃过滤器读取这些值即可知道
// 崩溃发生在哪个延迟删除对象上（delete 前的最后一次记录），无需逐行日志。
Dx12Object* volatile gPdDeletingObj = nullptr;  // 当前正在 delete 的对象
volatile long gPdDeletingIndex = -1;            // 其在 gPendingDeletes 中的下标
volatile long gPdDeletingTotal = 0;             // 本次 flush 的待删对象总数
volatile long gPdInProgress = 0;                // flush 重入保护（Interlocked）

// P6：SRV / sampler 描述符堆槽位复用。纹理 view 与 sampler 长会话累积分配，
// gNextSrv 单调递增会耗尽 4096 槽位（窗口 resize 触发 RenderTarget 重建 view
// 时崩溃："srv heap exhausted"）。对象销毁时把槽位归还 free-list。
std::vector<UINT> gFreeSrvSlots;
std::vector<UINT> gFreeSamplerSlots;

// P45 fix（崩溃根因）：以上两个容器会被多线程并发访问——
//   渲染线程：present 后 flushPendingDeletes() 遍历 gPendingDeletes 并
//             向 gFree*Slots 归还槽位；
//   主线程  ：JNI destroyObject() push_back、allocSrvSlot/allocSamplerSlot
//             从 gFree*Slots 取用。
// 此前完全无锁：渲染线程正在遍历 pending 时，主线程 push_back 触发 vector
// 扩容 → 渲染线程的迭代器指向已被释放的旧缓冲区 → 读到旧/垃圾 Dx12Object*
// → delete 已释放对象 → ComPtr<ID3D12Resource>::Release() 落到已析构内存
// → D3D12 调试层（D3D12SDKLayers.dll）判定 CORRUPTION 并
// RaiseException(0x0000087D) → 无调试器时进程终止。这就是"加载末期
// flushPendingDeletes: begin count=12425 后立刻 FATAL"的成因。
// 下面两个互斥量把所有对上述容器的访问串行化。
std::mutex gPendingMutex;   // 保护 gPendingDeletes
std::mutex gFreeSlotMutex;  // 保护 gFreeSrvSlots / gFreeSamplerSlots

// ---------------------------------------------------------------------------
// P60：Buffer 复用池（deferred-free allocator）。
//
// 现象：稳态采样显示主线程热点是 dx12CreateBuffer（每采样窗 20–31 次），
// 调用链 StagedVertexBuffer$GpuBufferPool.endFrame → close → dx12DestroyResource
// → 下一帧 acquire 池空 → Dx12GpuBuffer.<init> → dx12CreateBuffer。官方池每帧
// 都会 close 掉 available 池（其 Vulkan 实现下重新分配来自廉价的内存池，故无碍），
// 而我们的 close 会真正走 CreateCommittedResource：D3D12 最小分配粒度 64KB，
// DEFAULT 堆还需驱动侧零初始化 → 每帧风暴。
//
// 方案：复用既有「fence 门控延迟删除」路径——flushPendingDeletes 释放
// Kind::Buffer 时不再 delete，而是把对象转入按 (heapType, 256 对齐容量) 分档的
// 空闲池；createBuffer 优先取出复用其 ID3D12Resource。
// 安全性：入池仅发生在 requiredFence 已被 queue fence 覆盖之后（GPU 已不再引用
// 该资源），故复用无 hazard。容量封顶，超限即真释放，避免长会话内存膨胀。
// ---------------------------------------------------------------------------
struct PooledBuffer {
    Dx12Object* obj;  // 保持存活的对象（resource 已 Unmap、无在飞引用）
};
std::vector<PooledBuffer> gFreeBuffers;
size_t gFreeBufferBytes = 0;
std::mutex gFreeBufferMutex;  // 保护 gFreeBuffers / gFreeBufferBytes
constexpr size_t kMaxFreeBufferBytes = 96ull * 1024 * 1024;  // 96MB 封顶

// buffer 的 D3D12 资源容量（真实资源宽度；回退到逻辑 size 的 256 对齐）。
// 复用后 obj->size 会被设为更小的请求值，必须用资源真实宽度记账/匹配，
// 否则池内条目容量被低估，后续更大请求无法命中。
UINT64 bufferCapacity(const Dx12Object* o) {
    if (o->resource) {
        return (UINT64)o->resource->GetDesc().Width;
    }
    return ((UINT64)o->size + 255ULL) & ~255ULL;
}

// 从复用池取出容量 >= 请求值的 buffer（best-fit，最小可用者）；无匹配返回 nullptr。
// 之前要求容量完全相等，而实体渲染的 StagedVertexBuffer 尺寸逐帧变化 → 几乎每帧
// 全部 miss、走 CreateCommittedResource（D3D12 最小分配粒度 64KB + DEFAULT 堆
// 零初始化，是主线程最大热点）。改为「不小于请求值即可复用」，底层资源更大无害
// （消费方用的是 obj->size 逻辑长度）。
Dx12Object* takePooledBuffer(D3D12_HEAP_TYPE heapType, UINT64 capacity,
    D3D12_RESOURCE_FLAGS flags = D3D12_RESOURCE_FLAG_NONE) {
    std::lock_guard<std::mutex> lk(gFreeBufferMutex);
    size_t best = SIZE_MAX;
    UINT64 bestCap = 0;
    // P69：要求 UAV 的 buffer 绝不能复用没带 ALLOW_UNORDERED_ACCESS 的资源，
    // 否则 CreateUnorderedAccessView / 状态过渡会失败。
    const bool needUav =
        (flags & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS) != 0;
    for (size_t i = 0; i < gFreeBuffers.size(); ++i) {
        PooledBuffer& pb = gFreeBuffers[i];
        if (pb.obj->heapType != heapType) continue;
        if (needUav && pb.obj->resource &&
            (pb.obj->resource->GetDesc().Flags &
             D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS) == 0) {
            continue;
        }
        UINT64 cap = bufferCapacity(pb.obj);
        if (cap < capacity) continue;
        if (best == SIZE_MAX || cap < bestCap) {
            best = i;
            bestCap = cap;
        }
    }
    if (best == SIZE_MAX) return nullptr;
    Dx12Object* obj = gFreeBuffers[best].obj;
    gFreeBufferBytes -= bestCap;
    gFreeBuffers[best] = gFreeBuffers.back();
    gFreeBuffers.pop_back();
    return obj;
}

// 把 fence 已覆盖的 buffer 归还复用池；超容量则真释放。
void recyclePooledBuffer(Dx12Object* obj) {
    UINT64 capacity = bufferCapacity(obj);
    {
        std::lock_guard<std::mutex> lk(gFreeBufferMutex);
        if (gFreeBufferBytes + capacity <= kMaxFreeBufferBytes) {
            gFreeBuffers.push_back(PooledBuffer{obj});
            gFreeBufferBytes += capacity;
            return;
        }
    }
    delete obj;
}

// 释放所有 pending 删除对象。调用前提：没有打开的命令列表（全部已提交并
// 同步等待完成），此时被删资源不再被任何命令列表引用，可安全释放。
// 定义在匿名 namespace 外，以便 destroySurface 等跨编译单元调用。
// （见 dx12_device.cpp 第 235 行之后）

// 描述符堆槽位分配（P2 简单递增；P3 渲染层再做槽位回收）
UINT gNextSrv = 0;
UINT gNextRtv = 0;        // 持久 RTV 槽位（surface backbuffer 用，不随帧清零）
// (frame-level RTV/DSV slot counters moved into CommandContext for the ERROR 538 fix)
UINT gNextSampler = 0;

// P6 修复（srv heap exhausted）：Minecraft 资源包加载/窗口 resize 的瞬时
// 峰值会同时持有数千个 texture view（旧 view 在 pending 删除队列尚未归还
// 槽位 + 新 view 批量创建），4096 槽位实测耗尽 → 资源包被移除 → GUI draws
// 为空 → 渲染目标只剩 clear 色 → 黑屏（按钮有声音）。D3D12 CBV_SRV_UAV
// SHADER_VISIBLE 堆上限 1,000,000（Tier1），一次性开大彻底消除该崩溃点；
// free-list 槽位复用仍保留，覆盖长期会话的泄漏兜底。
// Issue #10：图集上传期间 TextureAtlas.uploadInitialContents 会为每个
// sprite 的每个 mip 级各创建一个 GpuTextureView（mipLevelCount ×
// staticSprites.size() 个），且整轮资源重载期间共享 encoder 的命令列表一直
// 未提交（gOpenListCount>0）→ 延迟删除的 view 槽位无法回收 → 累计 view 数
// 等于累计 draw 数。原 65536 在大整合包下同样接近耗尽（此前的 32768 ring
// 崩溃即发生在此阈值之前）。提升到 262144，为累计 view 留出约 4 倍余量。
constexpr UINT kSrvHeapSize = 262144;
constexpr UINT kRtvHeapSize = 2048;
// P24：帧级瞬态 RTV 堆容量。单帧 render pass 附件 + clear 数量远小于 256；
// 每帧从 0 复用（submit 阻塞等待 GPU 完成，CPU 侧重写描述符安全）。
constexpr UINT kFrameRtvHeapSize = 256;
constexpr UINT kDsvHeapSize = 256;
// 注意：D3D12 对 SAMPLER 描述符堆有硬上限 2048（所有 feature level），
// 扩到此值即为最大；再大 CreateDescriptorHeap 直接失败（曾设为 4096 导致
// 堆创建失败 → ensureDevice 半初始化 → createSampler 解引用 null 堆 AV）。
constexpr UINT kSamplerHeapSize = 2048;

// P6：瞬时描述符堆（drawHeap）每帧半区容量 + 总数（ring x4，配合三帧飞行）
// 注意：D3D12 root signature 的 descriptor table 从 heapBase 绝对寻址，
// GPU 命令列表在提交后仍会持续读取这些描述符直到 fence 完成。
// 三帧飞行（N、N+1、N+2 同时在空中），需要 4 个半区确保帧 N+2 写时
// 不会覆盖帧 N（GPU 仍在读）所使用的半区。
// P33 async：每帧段槽位数 = 同步 ring 保留区 + 各 worker 分区之和。
// 开启异步分区后，每段起始 kAsyncSyncRingReserve 个槽位归同步路径 ring，
// 其余 kAsyncWorkerSlotsPerSection 个槽位按 worker 均分（见
// PartitionedDescriptorAllocator::init）。两区严格互不重叠，故此处必须等于
// 二者之和，否则 worker 分区会越界写入相邻帧段。
constexpr UINT kDrawHeapPerFrame = kAsyncSyncRingReserve + kAsyncWorkerSlotsPerSection;
constexpr UINT kDrawHeapSections = 4;
constexpr UINT kDrawHeapSize = kDrawHeapPerFrame * kDrawHeapSections;

// P33 async：同步 ring 在当前帧段内可用的槽位数。
// 未开启异步分区（syncRingReserve==0）时同步路径独占整段；开启后每段起始的
// syncRingReserve 个槽位归同步 ring，其余归 worker 分区，二者绝不重叠。
inline UINT syncRingCapacity() {
    return gCtx.syncRingReserve > 0 ? gCtx.syncRingReserve : kDrawHeapPerFrame;
}

// P45 fix：pending 列表 / free-list 的加锁访问辅助（供本文件各处复用）。
size_t pendingDeletesCount() {
    std::lock_guard<std::mutex> lk(gPendingMutex);
    return gPendingDeletes.size();
}
int popFreeSrvSlot() {
    std::lock_guard<std::mutex> lk(gFreeSlotMutex);
    if (gFreeSrvSlots.empty()) return -1;
    int slot = (int)gFreeSrvSlots.back();
    gFreeSrvSlots.pop_back();
    return slot;
}
int popFreeSamplerSlot() {
    std::lock_guard<std::mutex> lk(gFreeSlotMutex);
    if (gFreeSamplerSlots.empty()) return -1;
    int slot = (int)gFreeSamplerSlots.back();
    gFreeSamplerSlots.pop_back();
    return slot;
}
size_t freeSrvSlotCount() {
    std::lock_guard<std::mutex> lk(gFreeSlotMutex);
    return gFreeSrvSlots.size();
}
size_t freeSamplerSlotCount() {
    std::lock_guard<std::mutex> lk(gFreeSlotMutex);
    return gFreeSamplerSlots.size();
}

// 从 free-list 复用或从堆尾分配一个 SRV 槽位；失败填充 err 返回 -1。
int allocSrvSlot(std::string& err) {
    int slot = popFreeSrvSlot();
    if (slot >= 0) return slot;
    // P6 兜底：堆满但存在未 flush 的延迟删除对象且没有打开的命令列表时，
    // 先 flush 一次再重试（正常路径 submit 后已 flush，此分支仅防御性的
    // 覆盖"批量 create+destroy 夹在两次 submit 之间"的时序）。
    // 注意：flush 内部会取 gFreeSlotMutex，故上面必须先释放锁（popFree*
    // 为独立作用域），否则死锁。
    if (gNextSrv >= kSrvHeapSize && gOpenListCount == 0 && pendingDeletesCount() > 0) {
        flushPendingDeletes();
        slot = popFreeSrvSlot();
        if (slot >= 0) return slot;
    }
    if (gNextSrv >= kSrvHeapSize) {
        // 诊断：若仍耗尽，打印堆使用画像定位泄漏（live 近似 = next - free，
        // 实际持有者 = next - free - pending 中未 flush 的 view）。
        err = "srv heap exhausted (next=" + std::to_string((long long)gNextSrv)
            + " free=" + std::to_string((long long)freeSrvSlotCount())
            + " pending=" + std::to_string((long long)pendingDeletesCount())
            + " openLists=" + std::to_string(gOpenListCount) + ")";
        return -1;
    }
    return (int)gNextSrv++;
}

// 同上，sampler 槽位。
int allocSamplerSlot(std::string& err) {
    int slot = popFreeSamplerSlot();
    if (slot >= 0) return slot;
    if (gNextSampler >= kSamplerHeapSize && gOpenListCount == 0 && pendingDeletesCount() > 0) {
        flushPendingDeletes();
        slot = popFreeSamplerSlot();
        if (slot >= 0) return slot;
    }
    if (gNextSampler >= kSamplerHeapSize) {
        err = "sampler heap exhausted (next=" + std::to_string((long long)gNextSampler)
            + " free=" + std::to_string((long long)freeSamplerSlotCount())
            + " pending=" + std::to_string((long long)pendingDeletesCount())
            + " openLists=" + std::to_string(gOpenListCount) + ")";
        return -1;
    }
    return (int)gNextSampler++;
}

bool createHeap(ID3D12Device* dev, D3D12_DESCRIPTOR_HEAP_TYPE type,
    UINT count, D3D12_DESCRIPTOR_HEAP_FLAGS flags, ComPtr<ID3D12DescriptorHeap>& out) {
    D3D12_DESCRIPTOR_HEAP_DESC desc{};
    desc.Type = type;
    desc.NumDescriptors = count;
    desc.Flags = flags;
    if (FAILED(dev->CreateDescriptorHeap(&desc, IID_PPV_ARGS(&out)))) return false;
    // 538 归因：描述符堆也命名（消息里会打印 heap 名而不是 'Unnamed ...'）。
    setDebugNameUtf8(out.Get(), "dx12-desc-heap type=%d flags=0x%x count=%u",
        (int)type, (unsigned)flags, count);
    return true;
}

std::string hrText(HRESULT hr) {
    char buf[64];
    snprintf(buf, sizeof(buf), "HRESULT 0x%08lX", (unsigned long)hr);
    return buf;
}

// ---------------------------------------------------------------------------
// D3D12 调试层验证消息的独立汇（与 dll-diag.log 分离）。
//
// 背景：原生 stderr 不会进入 Minecraft 日志；调试层消息实测可达每秒数百条，
// 直接写 dll-diag.log 会淹没常规诊断。因此这里：
//   1. 写到独立文件 <workspace>\dll-diag-validation.log（追加 + 逐行 fflush）；
//   2. 按 (severity, messageID, description) 去重：每条唯一消息只写一次首行，
//      计数按 2 的幂增量写、每 30s 写一份完整清单、按 severity 写总量；
//   3. 默认只记录 CORRUPTION/ERROR/WARNING；INFO 需要 DX12_DEBUG_LAYER_INFO=1
//      （INFO 数量大且基本没有可行动价值）。
//
// 开关：DX12_DEBUG_LAYER=1 启用调试层；DX12_DEBUG_GPU_VALIDATION=1 叠加
// GPU-based validation。两者都只由环境变量控制，默认关闭（发布构建无验证开销）。
// ---------------------------------------------------------------------------
// Validation sink lives in the same workspace as dll-diag.log (resolved from
// $DX12_WORKSPACE / DLL directory, see dx12_diag_log.h). The path used to be a
// hardcoded absolute path to the author's default-workspace.
const char* validationLogPath() {
    static const std::string sPath = diagArtifactPath("dll-diag-validation.log");
    return sPath.c_str();
}
constexpr size_t kValMaxUnique = 512;   // 去重表上限：防止异常描述（含指针）无限增长
constexpr size_t kValRecentMax = 16;    // 设备移除诊断保留的最近消息条数

struct ValEntry {
    int severity = 0;
    int id = 0;
    std::string desc;
    UINT64 count = 0;
    double lastCountLogMs = 0.0;
};

std::mutex gValMutex;
std::vector<ValEntry> gValEntries;
std::vector<std::string> gValRecent;
UINT64 gValTotals[5] = {0, 0, 0, 0, 0};
UINT64 gValTotalMessages = 0;
UINT64 gValOverflowUnique = 0;
UINT64 gValSinceTotals = 0;
double gValLastTotalsMs = 0.0;
double gValLastInventoryMs = 0.0;
bool gValInfoEnabled = false;
FILE* gValFile = nullptr;
bool gValidationActive = false;
bool gGpuValidationActive = false;
// InfoQueue1 同步回调是否注册成功。失败时退回轮询 InfoQueue（见 dumpInfoQueueMessages）。
bool gInfoQueueCallbackRegistered = false;

double valNowMs() {
    using clock = std::chrono::steady_clock;
    static const clock::time_point sStart = clock::now();
    return std::chrono::duration<double, std::milli>(clock::now() - sStart).count();
}

const char* valSevName(int severity) {
    static const char* kSev[] = {"CORRUPTION", "ERROR", "WARNING", "INFO", "MESSAGE"};
    return (severity >= 0 && severity <= 4) ? kSev[severity] : "?";
}

// 调试层描述是单行文本，但设备移除路径的描述可能带换行；压成单行便于 grep。
std::string valOneLine(const char* text) {
    std::string s = text ? text : "";
    for (char& c : s) {
        if (c == '\r' || c == '\n' || c == '\t') c = ' ';
    }
    if (s.size() > 1400) s.resize(1400);
    return s;
}

// 调用方必须持有 gValMutex。
void valWriteLocked(const char* fmt, ...) {
    if (!gValFile) return;
    char msg[1800];
    va_list ap;
    va_start(ap, fmt);
    std::vsnprintf(msg, sizeof(msg), fmt, ap);
    va_end(ap);
    msg[sizeof(msg) - 1] = '\0';
    std::fprintf(gValFile, "[t=%9.1fms] %s\n", valNowMs(), msg);
    std::fflush(gValFile);
}

// 调用方必须持有 gValMutex。
void valWriteTotalsLocked(const char* why) {
    valWriteLocked("[val-totals] %s total=%llu unique=%zu corruption=%llu error=%llu "
                   "warning=%llu info=%llu overflow_unique=%llu",
        why, (unsigned long long)gValTotalMessages, gValEntries.size(),
        (unsigned long long)gValTotals[0], (unsigned long long)gValTotals[1],
        (unsigned long long)gValTotals[2], (unsigned long long)gValTotals[3],
        (unsigned long long)gValOverflowUnique);
    gValLastTotalsMs = valNowMs();
}

// 调用方必须持有 gValMutex。完整清单（每条唯一消息一行最终计数）。
void valWriteInventoryLocked(const char* why) {
    valWriteLocked("[val-inventory] %s unique=%zu total=%llu", why, gValEntries.size(),
        (unsigned long long)gValTotalMessages);
    for (const ValEntry& e : gValEntries) {
        valWriteLocked("[val] sev=%s id=%d count=%llu desc=%s", valSevName(e.severity),
            e.id, (unsigned long long)e.count, e.desc.c_str());
    }
    valWriteTotalsLocked(why);
    gValLastInventoryMs = valNowMs();
}

// 开始一次验证会话（设备创建成功后调用一次）。返回文件是否可写。
bool validationBeginSession(bool gpuValidation) {
    std::lock_guard<std::mutex> lk(gValMutex);
    if (gValFile) {
        std::fclose(gValFile);
        gValFile = nullptr;
    }
    gValEntries.clear();
    gValRecent.clear();
    for (UINT64& v : gValTotals) v = 0;
    gValTotalMessages = 0;
    gValOverflowUnique = 0;
    gValSinceTotals = 0;
    gValLastTotalsMs = valNowMs();
    gValLastInventoryMs = valNowMs();
    gValidationActive = true;
    gGpuValidationActive = gpuValidation;
    gInfoQueueCallbackRegistered = false;  // 新设备需要重新注册 InfoQueue1 回调
    const char* info = std::getenv("DX12_DEBUG_LAYER_INFO");
    gValInfoEnabled = (info && info[0] == '1');
    gValFile = std::fopen(validationLogPath(), "a");
    if (!gValFile) {
        gValidationActive = false;
        return false;
    }
    std::fprintf(gValFile, "=== dx12 validation log opened (append) pid=%lu gpu_validation=%d ===\n",
        (unsigned long)GetCurrentProcessId(), gpuValidation ? 1 : 0);
    std::fflush(gValFile);
    valWriteLocked("[val-session] begin pid=%lu layer=1 gpu_validation=%d info=%d sink=%s",
        (unsigned long)GetCurrentProcessId(), gpuValidation ? 1 : 0, gValInfoEnabled ? 1 : 0,
        validationLogPath());
    return true;
}

// 记录一条调试层消息。线程安全；去重 + 限频写盘。
void validationRecord(int severity, int id, const char* description) {
    if (severity < 0 || severity > 4) return;
    std::lock_guard<std::mutex> lk(gValMutex);
    if (!gValidationActive || !gValFile) return;
    if (severity > 2 && !gValInfoEnabled) return;  // 默认丢弃 INFO/MESSAGE
    ++gValTotals[severity];
    ++gValTotalMessages;
    ++gValSinceTotals;
    const double now = valNowMs();
    std::string desc = valOneLine(description);

    ValEntry* found = nullptr;
    for (ValEntry& e : gValEntries) {
        if (e.severity == severity && e.id == id && e.desc == desc) {
            found = &e;
            break;
        }
    }
    if (!found) {
        if (gValEntries.size() >= kValMaxUnique) {
            if (gValOverflowUnique++ == 0) {
                valWriteLocked("[val] unique-message cap (%zu) reached; further unique "
                               "messages are counted in overflow_unique, not listed",
                    kValMaxUnique);
            }
        } else {
            ValEntry e;
            e.severity = severity;
            e.id = id;
            e.desc = desc;
            e.count = 1;
            e.lastCountLogMs = now;
            gValEntries.push_back(e);
            valWriteLocked("[val] first sev=%s id=%d count=1 desc=%s",
                valSevName(severity), id, desc.c_str());
            // 新唯一消息出现时顺手刷新一次总量，便于按时间定位。
            valWriteTotalsLocked("new-unique");
        }
    } else {
        ++found->count;
        const UINT64 c = found->count;
        // 2/4/8/... 的幂次 + 每 10s 最多一次：既有早期重复证据，又不会刷屏。
        const bool powerOfTwo = (c & (c - 1)) == 0;
        if (powerOfTwo || (now - found->lastCountLogMs) >= 10000.0) {
            found->lastCountLogMs = now;
            valWriteLocked("[val-count] sev=%s id=%d count=%llu desc=%s",
                valSevName(found->severity), found->id, (unsigned long long)c,
                found->desc.c_str());
        }
    }

    // 设备移除诊断用最近消息（不参与去重统计）。
    char recent[1600];
    std::snprintf(recent, sizeof(recent), "%s#%d %s", valSevName(severity), id,
        desc.c_str());
    gValRecent.push_back(recent);
    if (gValRecent.size() > kValRecentMax) gValRecent.erase(gValRecent.begin());

    // 每 5s 至多一条 severity 总量；每 30s 一份完整清单（进程被强杀也不会丢计数）。
    if ((gValSinceTotals >= 64 || (now - gValLastTotalsMs) >= 5000.0) &&
        (now - gValLastTotalsMs) >= 5000.0) {
        gValSinceTotals = 0;
        valWriteTotalsLocked("periodic");
    }
    if ((now - gValLastInventoryMs) >= 30000.0) {
        valWriteInventoryLocked("periodic");
    }
}

// 最近消息的短文本（deviceStatusText 用）。
std::string validationRecentText() {
    std::lock_guard<std::mutex> lk(gValMutex);
    if (gValRecent.empty()) return std::string();
    std::string s;
    for (const std::string& r : gValRecent) {
        if (!s.empty()) s += " || ";
        s += r;
    }
    return s;
}

// 结束验证会话：写最终清单并关闭文件（destroyDevice 调用；客户端保持 in-world
// 时不会走到这里，周期清单已覆盖）。
void validationEndSession() {
    std::lock_guard<std::mutex> lk(gValMutex);
    if (!gValidationActive) {
        if (gValFile) { std::fclose(gValFile); gValFile = nullptr; }
        return;
    }
    valWriteInventoryLocked("final");
    valWriteLocked("[val-session] end pid=%lu total=%llu unique=%zu",
        (unsigned long)GetCurrentProcessId(), (unsigned long long)gValTotalMessages,
        gValEntries.size());
    if (gValFile) {
        std::fclose(gValFile);
        gValFile = nullptr;
    }
    gValidationActive = false;
}

// 创建 adapter 查询用的 factory + LUID 适配器枚举
std::string queryAdapterName(ID3D12Device* dev) {
    try {
        ComPtr<IDXGIFactory4> factory;
        if (FAILED(CreateDXGIFactory1(IID_PPV_ARGS(&factory)))) return "<factory failed>";
        ComPtr<IDXGIAdapter> adapter;
        if (FAILED(factory->EnumAdapterByLuid(dev->GetAdapterLuid(), IID_PPV_ARGS(&adapter))))
            return "<enum adapter failed>";
        DXGI_ADAPTER_DESC desc{};
        if (FAILED(adapter->GetDesc(&desc))) return "<get desc failed>";
        char name[256] = {};
        WideCharToMultiByte(CP_UTF8, 0, desc.Description, -1, name, sizeof(name), nullptr, nullptr);
        return name;
    } catch (...) {
        return "<exception>";
    }
}

// ---------------------------------------------------------------------------
// DRED (Device Removed Extended Data)
//
// The 0x887A0005 device removals leave nothing useful behind unless DRED was
// armed BEFORE device creation. This is env-gated: DX12_DRED=1, or any
// validation run (DX12_DEBUG_LAYER=1) so debugging sessions get it for free.
// The settings object must be configured before D3D12CreateDevice. Microsoft's
// documented accessor is D3D12GetDebugInterface; DXGIGetDebugInterface1 only
// provides the (older) DXGI debug interface and returns E_NOINTERFACE for the
// DRED settings interface on current runtimes. The output is queried from the
// device after a removal.
// ---------------------------------------------------------------------------
void enableDredIfRequested() {
    static bool sDone = false;
    if (sDone) return;
    sDone = true;
    const char* dred = std::getenv("DX12_DRED");
    const char* layer = std::getenv("DX12_DEBUG_LAYER");
    const bool on = (dred && dred[0] == '1') || (layer && layer[0] == '1');
    if (!on) {
        return;
    }
    ComPtr<ID3D12DeviceRemovedExtendedDataSettings> settings;
    HRESULT hr = D3D12GetDebugInterface(IID_PPV_ARGS(&settings));
    const char* via = "D3D12GetDebugInterface";
    if (FAILED(hr) || !settings) {
        // Keep the DXGI path only as a fallback for older runtimes.
        settings.Reset();
        hr = DXGIGetDebugInterface1(0, IID_PPV_ARGS(&settings));
        via = "DXGIGetDebugInterface1";
    }
    if (FAILED(hr) || !settings) {
        diagLogLine("[dx12-dred] %s(ID3D12DeviceRemovedExtendedDataSettings) "
                    "failed (0x%08X) — DRED unavailable", via, (unsigned)hr);
        return;
    }
    settings->SetAutoBreadcrumbsEnablement(D3D12_DRED_ENABLEMENT_FORCED_ON);
    settings->SetPageFaultEnablement(D3D12_DRED_ENABLEMENT_FORCED_ON);
    diagLogLine("[dx12-dred] DRED enabled for this device via %s: "
                "auto-breadcrumbs=FORCED_ON page-fault=FORCED_ON (a device removal "
                "will log the last command list and breadcrumb)", via);
}

std::string wideToUtf8Dred(const wchar_t* w) {
    if (!w || !w[0]) return std::string();
    const int n = WideCharToMultiByte(CP_UTF8, 0, w, -1, nullptr, 0, nullptr, nullptr);
    if (n <= 1) return std::string();
    std::string s((size_t)n - 1, '\0');
    WideCharToMultiByte(CP_UTF8, 0, w, -1, s.data(), n, nullptr, nullptr);
    return s;
}

static const char* autoBreadcrumbOpName(D3D12_AUTO_BREADCRUMB_OP op) {
    switch (op) {
        case D3D12_AUTO_BREADCRUMB_OP_SETMARKER: return "SETMARKER";
        case D3D12_AUTO_BREADCRUMB_OP_BEGINEVENT: return "BEGINEVENT";
        case D3D12_AUTO_BREADCRUMB_OP_ENDEVENT: return "ENDEVENT";
        case D3D12_AUTO_BREADCRUMB_OP_DRAWINSTANCED: return "DRAWINSTANCED";
        case D3D12_AUTO_BREADCRUMB_OP_DRAWINDEXEDINSTANCED: return "DRAWINDEXEDINSTANCED";
        case D3D12_AUTO_BREADCRUMB_OP_EXECUTEINDIRECT: return "EXECUTEINDIRECT";
        case D3D12_AUTO_BREADCRUMB_OP_DISPATCH: return "DISPATCH";
        case D3D12_AUTO_BREADCRUMB_OP_COPYBUFFERREGION: return "COPYBUFFERREGION";
        case D3D12_AUTO_BREADCRUMB_OP_COPYTEXTUREREGION: return "COPYTEXTUREREGION";
        case D3D12_AUTO_BREADCRUMB_OP_COPYRESOURCE: return "COPYRESOURCE";
        case D3D12_AUTO_BREADCRUMB_OP_COPYTILES: return "COPYTILES";
        case D3D12_AUTO_BREADCRUMB_OP_RESOLVESUBRESOURCE: return "RESOLVESUBRESOURCE";
        case D3D12_AUTO_BREADCRUMB_OP_CLEARRENDERTARGETVIEW: return "CLEARRENDERTARGETVIEW";
        case D3D12_AUTO_BREADCRUMB_OP_CLEARUNORDEREDACCESSVIEW: return "CLEARUNORDEREDACCESSVIEW";
        case D3D12_AUTO_BREADCRUMB_OP_CLEARDEPTHSTENCILVIEW: return "CLEARDEPTHSTENCILVIEW";
        case D3D12_AUTO_BREADCRUMB_OP_RESOURCEBARRIER: return "RESOURCEBARRIER";
        case D3D12_AUTO_BREADCRUMB_OP_EXECUTEBUNDLE: return "EXECUTEBUNDLE";
        case D3D12_AUTO_BREADCRUMB_OP_PRESENT: return "PRESENT";
        case D3D12_AUTO_BREADCRUMB_OP_RESOLVEQUERYDATA: return "RESOLVEQUERYDATA";
        case D3D12_AUTO_BREADCRUMB_OP_BEGINSUBMISSION: return "BEGINSUBMISSION";
        case D3D12_AUTO_BREADCRUMB_OP_ENDSUBMISSION: return "ENDSUBMISSION";
        case D3D12_AUTO_BREADCRUMB_OP_WRITEBUFFERIMMEDIATE: return "WRITEBUFFERIMMEDIATE";
        case D3D12_AUTO_BREADCRUMB_OP_BUILDRAYTRACINGACCELERATIONSTRUCTURE: return "BUILDRAYTRACINGACCELERATIONSTRUCTURE";
        case D3D12_AUTO_BREADCRUMB_OP_COPYRAYTRACINGACCELERATIONSTRUCTURE: return "COPYRAYTRACINGACCELERATIONSTRUCTURE";
        case D3D12_AUTO_BREADCRUMB_OP_DISPATCHRAYS: return "DISPATCHRAYS";
        case D3D12_AUTO_BREADCRUMB_OP_SETPIPELINESTATE1: return "SETPIPELINESTATE1";
        default: return "OP";
    }
}

// Names/types of the DRED allocations whose VA ranges match the page fault:
// existing first, then recently freed. A freed matching allocation is the
// classic use-after-free signal (CASE-0003).
static std::string dredAllocationNodes(const D3D12_DRED_ALLOCATION_NODE* head,
                                       const char* tag, int maxNodes) {
    std::string s;
    int shown = 0;
    for (const D3D12_DRED_ALLOCATION_NODE* n = head; n && shown < maxNodes;
         n = n->pNext, ++shown) {
        s += " | ";
        s += tag;
        s += "[" + std::to_string(shown) + "] type="
            + std::to_string((long long)n->AllocationType);
        const std::string name = wideToUtf8Dred(n->ObjectNameW);
        if (!name.empty()) s += " name=" + name;
    }
    return s;
}

// Called from deviceStatusText() when the device is removed: the auto-breadcrumb
// chain names the command list that was running and which recorded op was last
// completed, which is usually enough to identify the guilty pass.
std::string dredDiagnostics() {
    std::string s;
    if (!gCtx.device) return s;
    ComPtr<ID3D12DeviceRemovedExtendedData> dred;
    if (FAILED(gCtx.device.As(&dred)) || !dred) {
        return s;
    }
    D3D12_DRED_AUTO_BREADCRUMBS_OUTPUT crumbs{};
    if (SUCCEEDED(dred->GetAutoBreadcrumbsOutput(&crumbs))
        && crumbs.pHeadAutoBreadcrumbNode) {
        int shown = 0;
        int total = 0;
        for (const D3D12_AUTO_BREADCRUMB_NODE* n = crumbs.pHeadAutoBreadcrumbNode;
             n; n = n->pNext, ++total) {
            if (shown >= 12) {
                continue;
            }
            const UINT count = n->BreadcrumbCount;
            const UINT done = (n->pLastBreadcrumbValue && *n->pLastBreadcrumbValue <= count)
                ? *n->pLastBreadcrumbValue : count;
            s += " | dred[" + std::to_string(shown) + "] cmdlist=";
            const std::string name = wideToUtf8Dred(n->pCommandListDebugNameW);
            s += name.empty() ? "<unnamed>" : name;
            const std::string queue = wideToUtf8Dred(n->pCommandQueueDebugNameW);
            s += " queue=" + (queue.empty() ? std::string("<unnamed>") : queue);
            s += " ops=" + std::to_string((long long)count)
                + " done=" + std::to_string((long long)done);
            if (n->pCommandHistory && done < count) {
                const D3D12_AUTO_BREADCRUMB_OP op = n->pCommandHistory[done];
                s += " nextOp=" + std::string(autoBreadcrumbOpName(op))
                    + "(" + std::to_string((long long)op) + ")";
            }
            ++shown;
        }
        if (total > 0) {
            s += " | dredNodes=" + std::to_string((long long)total);
            if (shown < total) {
                s += "(shown=" + std::to_string((long long)shown) + ")";
            }
        }
    }
    D3D12_DRED_PAGE_FAULT_OUTPUT fault{};
    if (SUCCEEDED(dred->GetPageFaultAllocationOutput(&fault)) && fault.PageFaultVA != 0) {
        char buf[64];
        std::snprintf(buf, sizeof(buf), "0x%llX", (unsigned long long)fault.PageFaultVA);
        s += " | dred-pagefault=" + std::string(buf);
        s += dredAllocationNodes(fault.pHeadExistingAllocationNode, "pf-existing", 6);
        s += dredAllocationNodes(fault.pHeadRecentFreedAllocationNode, "pf-freed", 6);
    }
    return s;
}

// 设备移除诊断：GetDeviceRemovedReason + 调试层最近消息（定位 0x887A0005 根因）。
std::string deviceStatusText() {
    std::string s;
    if (!gCtx.device) return s;
    HRESULT reason = gCtx.device->GetDeviceRemovedReason();
    s += "GetDeviceRemovedReason=" + hrText(reason);
    if (reason == DXGI_ERROR_DEVICE_REMOVED || reason == DXGI_ERROR_DEVICE_RESET
        || reason == DXGI_ERROR_DEVICE_HUNG) {
        const std::string dred = dredDiagnostics();
        if (!dred.empty()) s += dred;
    }
    if (gCtx.infoQueue) {
        UINT64 count = gCtx.infoQueue->GetNumStoredMessages();
        UINT64 start = count > 24 ? count - 24 : 0;
        for (UINT64 i = start; i < count; ++i) {
            SIZE_T len = 0;
            if (FAILED(gCtx.infoQueue->GetMessage((UINT)i, nullptr, &len))) continue;
            std::vector<char> buf(len > 0 ? len : 1);
            D3D12_MESSAGE* msg = reinterpret_cast<D3D12_MESSAGE*>(buf.data());
            if (SUCCEEDED(gCtx.infoQueue->GetMessage((UINT)i, msg, &len))) {
                s += " | msg[" + std::to_string((long long)i) + "](";
                s += msg->pDescription ? msg->pDescription : "";
                s += ")";
            }
        }
    }
    // InfoQueue 每帧被清空（防止长期会话内存增长），因此这里再附上独立汇里
    // 保留的最近消息——设备移除路径仍能看到导致移除的最后几条验证消息。
    const std::string recent = validationRecentText();
    if (!recent.empty()) s += " | validation-recent: " + recent;
    return s;
}

// P6 诊断：读取并清空调试层 InfoQueue。验证消息已经由 InfoQueue1 同步回调
// 送进独立验证日志；这里每帧清空存储，避免调试层在数分钟会话里无限累积
// 消息字符串（实测会到数十 MB）。若回调注册失败（旧系统缺少 InfoQueue1），
// 则退回轮询：把最近 256 条读出来交给同一个去重记录器，再清空。
void dumpInfoQueueMessages(bool forceRecord = false) {
    if (!gCtx.infoQueue) return;
    const UINT64 count = gCtx.infoQueue->GetNumStoredMessages();
    if (count == 0) return;
    if (forceRecord || !gInfoQueueCallbackRegistered) {
        const UINT64 start = count > 256 ? count - 256 : 0;
        for (UINT64 i = start; i < count; ++i) {
            SIZE_T len = 0;
            if (FAILED(gCtx.infoQueue->GetMessage((UINT)i, nullptr, &len))) continue;
            std::vector<char> buf(len > 0 ? len : 1);
            D3D12_MESSAGE* msg = reinterpret_cast<D3D12_MESSAGE*>(buf.data());
            if (SUCCEEDED(gCtx.infoQueue->GetMessage((UINT)i, msg, &len))) {
                validationRecord((int)msg->Severity, (int)msg->ID,
                    msg->pDescription ? msg->pDescription : "");
            }
        }
    }
    gCtx.infoQueue->ClearStoredMessages();
}

}  // namespace

// 释放所有 pending 删除对象。调用前提：没有打开的命令列表（全部已提交并
// 同步等待完成），此时被删资源不再被任何命令列表引用，可安全释放。
// 定义在此处（匿名 namespace 外）以便 destroySurface 等跨编译单元调用。
void flushPendingDeletes(bool force) {
    // P44：重入/并发保护。flush 可能来自渲染线程（present 后）、主线程
    // （allocSrvSlot 堆满兜底）或 destroyCommandEncoder；若两处同时进入，
    // 会并发遍历/修改同一个 std::vector → 迭代器失效 + double free。
    // 拿到锁的线程先跑完，另一线程直接返回（对象留待下次 flush）。
    if (InterlockedExchange(&gPdInProgress, 1) != 0) {
        dbgLog("flushPendingDeletes: concurrent/re-entrant call skipped (pending=%lld)",
            (long long)pendingDeletesCount());
        return;
    }
    // P46 fix：只摘出 GPU 确已完成（queueFence 已推进到 requiredFence）的条目。
    // force=true 用于进程退出：此时必须释放全部，否则遗留 live object；
    // 调用方须自行保证 GPU 已空闲（见 destroyDevice 的 fence drain）。
    UINT64 gpuDone = UINT64_MAX;
    if (!force && gCtx.queueFence) {
        gpuDone = gCtx.queueFence->GetCompletedValue();
    }
    // P45 fix：在锁内把可释放条目摘出到本地，随后在锁外逐个 delete。
    // 这样既杜绝与主线程 destroyObject() 的 push_back 竞争（扩容导致迭代器
    // 失效 → double free），又不会在耗时的 delete 期间长时间持锁。
    //
    // P47 fix（#921 根因）：先把"阻塞于打开列表"（kFenceBlockedByOpenList）的
    // 条目回填为真实门槛。前提是此刻没有打开的命令列表（各调用点均以
    // gOpenListCount==0 为前提）——说明 destroy 时那些打开的列表现已全部提交，
    // 其 queue fence 值必然 ≤ 当前 gCtx.queueFenceValue（含 present flip 的推进），
    // 故以当前值作为这些对象的上界门槛，再按 gpuDone 判定是否可释放。
    const bool canResolveBlocked = (gOpenListCount == 0);
    const UINT64 resolveFence = gCtx.queueFenceValue;
    std::vector<PendingDelete> local;
    {
        std::lock_guard<std::mutex> lk(gPendingMutex);
        std::vector<PendingDelete> keep;
        keep.reserve(gPendingDeletes.size());
        for (PendingDelete& pd : gPendingDeletes) {
            if (force) {
                local.push_back(pd);
                continue;
            }
            if (pd.requiredFence == kFenceBlockedByOpenList) {
                if (!canResolveBlocked) { keep.push_back(pd); continue; }
                pd.requiredFence = resolveFence;  // 回填后随下一帧 gpuDone 推进释放
            }
            if (pd.requiredFence <= gpuDone) {
                local.push_back(pd);
            } else {
                keep.push_back(pd);
            }
        }
        gPendingDeletes.swap(keep);
    }
    gPdDeletingTotal = (long)local.size();
    if (gPdDeletingTotal > 0) {
        // 逐帧诊断（每帧 1 次 stderr+文件 flush）→ DEBUG，需 DX12_LOG_VERBOSE=1 才输出。
        dbgLogDebug("flushPendingDeletes: begin count=%ld deferred=%lld gpuDone=%llu",
            gPdDeletingTotal, (long long)pendingDeletesCount(),
            (unsigned long long)gpuDone);
    }
    long idx = 0;
    for (const PendingDelete& pd : local) {
        Dx12Object* o = pd.obj;
        gPdDeletingObj = o;
        gPdDeletingIndex = idx++;
        // 先归还描述符堆槽位（delete 后句柄失效，须在此前完成）
        if (o->descSlot >= 0) {
            std::lock_guard<std::mutex> lk(gFreeSlotMutex);
            if (o->kind == Dx12Object::Kind::TextureView) {
                gFreeSrvSlots.push_back((UINT)o->descSlot);
            } else if (o->kind == Dx12Object::Kind::Sampler) {
                gFreeSamplerSlots.push_back((UINT)o->descSlot);
            }
        }
        // P60：Buffer 转入复用池（而非 delete），供 createBuffer 复用底层
        // ID3D12Resource，消除每帧 CreateCommittedResource 风暴。force=true
        // （设备销毁）时仍直接释放，避免残留资源。
        if (!force && o->kind == Dx12Object::Kind::Buffer) {
            recyclePooledBuffer(o);
            continue;
        }
        delete o;
    }
    gPdDeletingObj = nullptr;
    gPdDeletingIndex = -1;
    gPdDeletingTotal = 0;
    InterlockedExchange(&gPdInProgress, 0);
    // 逐帧诊断 → DEBUG，需 DX12_LOG_VERBOSE=1 才输出。
    dbgLogDebug("flushPendingDeletes: done");
}

// 毫秒时间戳（QPC），供诊断插桩打印精确阻塞点（渲染线程卡死排查用）。
double nowMs() {
    LARGE_INTEGER f, c;
    QueryPerformanceFrequency(&f);
    QueryPerformanceCounter(&c);
    return (double)c.QuadPart * 1000.0 / (double)f.QuadPart;
}

// P15: 日志级别 - 默认只输出 WARNING 及以上；设置环境变量 DX12_LOG_VERBOSE=1 开启 INFO/DEBUG
static int gLogLevel = 1; // WARN=1; ERR=0, WARN=1, INFO=2, DEBUG=3

// 诊断插桩：打印到 stderr（PCL 启动器会写入游戏日志；不影响 debug.log）。
// P12：同时镜像写入独立日志文件——PCL 启动器死锁/游戏异常退出时
// stderr 重定向的游戏日志丢失，此独立文件随写随刷，进程挂起也能看到卡死点
// 的最后一条原生调用（fence 等待 / destroy 路径）。
// P30：镜像写入仅当环境变量 DX12_NATIVE_LOG_FILE 非空时启用；复用 static
// FILE* 句柄（首次 fopen 后保持打开，进程退出时无需刻意关闭），删除逐行
// fopen/fclose，避免渲染热路径每次日志的系统调用开销。
static void mirrorLogToFile(const char* line) {
    static FILE* s_mirrorFile = nullptr;
    const char* path = std::getenv("DX12_NATIVE_LOG_FILE");
    if (!path || !*path) return;  // 未显式启用则不写镜像文件
    if (!s_mirrorFile) {
        s_mirrorFile = std::fopen(path, "a");
        if (!s_mirrorFile) return;
    }
    std::fprintf(s_mirrorFile, "%s\n", line);
    std::fflush(s_mirrorFile);
}

void dbgLog(const char* fmt, ...) {
    if (gLogLevel < 1) return; // WARN=1, ERR=0
    char line[2048];
    va_list ap;
    va_start(ap, fmt);
    std::vsnprintf(line, sizeof(line), fmt, ap);
    va_end(ap);
    double t = nowMs();
    char full[2304];
    std::snprintf(full, sizeof(full), "[dx12][t=%8.1fms] %s", t, line);
    std::fprintf(stderr, "%s\n", full);
    fflush(stderr);
    mirrorLogToFile(full);
}
void dbgLogInfo(const char* fmt, ...) {
    if (gLogLevel < 2) return; // INFO=2
    char line[2048];
    va_list ap;
    va_start(ap, fmt);
    std::vsnprintf(line, sizeof(line), fmt, ap);
    va_end(ap);
    double t = nowMs();
    char full[2304];
    std::snprintf(full, sizeof(full), "[dx12][t=%8.1fms] %s", t, line);
    std::fprintf(stderr, "%s\n", full);
    fflush(stderr);
    mirrorLogToFile(full);
}
void dbgLogDebug(const char* fmt, ...) {
    if (gLogLevel < 3) return; // DEBUG=3
    char line[2048];
    va_list ap;
    va_start(ap, fmt);
    std::vsnprintf(line, sizeof(line), fmt, ap);
    va_end(ap);
    double t = nowMs();
    char full[2304];
    std::snprintf(full, sizeof(full), "[dx12][t=%8.1fms] %s", t, line);
    std::fprintf(stderr, "%s\n", full);
    fflush(stderr);
    mirrorLogToFile(full);
}
void setLogLevel(int level) {
    gLogLevel = (level < 0) ? 0 : (level > 3) ? 3 : level;
}

// P44 诊断：D3D12 调试层同步消息回调。
// 调试层判定 CORRUPTION（severity=0）时默认 break——无调试器时表现为
// RaiseException(0x87D) → 未处理异常 → 进程终止。InfoQueue 轮询来不及，只有
// 同步回调能在抛异常前抓到这条消息。现在统一交给 validationRecord()：去重后
// 写独立验证文件（原生 stderr 不进入游戏日志，且逐条打印会拖慢帧率）。
DWORD gInfoQueueCookie = 0;
void CALLBACK dx12DebugMessageCallback(D3D12_MESSAGE_CATEGORY /*category*/,
    D3D12_MESSAGE_SEVERITY severity, D3D12_MESSAGE_ID id,
    LPCSTR description, void* /*context*/) {
    validationRecord((int)severity, (int)id, description);
}

// ---------------------------------------------------------------------------
// 设备生命周期
// ---------------------------------------------------------------------------

// P33 诊断：全局未处理异常过滤器。上一次运行在第二次 dx12CreateSurface 内部静默崩溃
// （无错误输出、无 JVM 崩溃日志），无法定位。这里在进程因原生异常终止前打印异常码、
// 出错地址及其所属模块（DLL 名），便于判断崩溃发生在 nvapi/DXGI 还是本模块。
LONG WINAPI dx12CrashFilter(EXCEPTION_POINTERS* ep) {
    if (ep != nullptr && ep->ExceptionRecord != nullptr) {
        EXCEPTION_RECORD* rec = ep->ExceptionRecord;
        char modPath[MAX_PATH] = "<unknown>";
        HMODULE mod = nullptr;
        if (GetModuleHandleExA(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS |
                               GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                               reinterpret_cast<LPCSTR>(rec->ExceptionAddress), &mod)) {
            GetModuleFileNameA(mod, modPath, MAX_PATH);
        }
        std::fprintf(stderr,
            "[dx12] FATAL native exception code=0x%08X addr=%p tid=%lu module=%s\n",
            (unsigned)rec->ExceptionCode, rec->ExceptionAddress,
            (unsigned long)GetCurrentThreadId(), modPath);
        // P44 诊断：延迟删除状态。若崩溃发生在 flushPendingDeletes 内，
        // 这里能直接看到正被 delete 的对象指针 / 下标 / 本批总数。
        std::fprintf(stderr,
            "[dx12] FATAL context: pendingDeletes=%lld openList=%d flushInProgress=%ld "
            "deletingObj=%p deletingIndex=%ld deletingTotal=%ld\n",
            (long long)gPendingDeletes.size(), gOpenListCount, (long)gPdInProgress,
            (void*)gPdDeletingObj, (long)gPdDeletingIndex, (long)gPdDeletingTotal);
        // P44 诊断：正被 delete 的对象详情。若该对象确为 Texture/Buffer
        // （resource != null），说明崩溃在其 ID3D12Resource::Release()。
        Dx12Object* dObj = gPdDeletingObj;
        if (dObj) {
            std::fprintf(stderr,
                "[dx12] FATAL deletingObj: kind=%d descSlot=%d resource=%p "
                "sourceTexture=%p mappedPtr=%p size=%lld\n",
                (int)dObj->kind, dObj->descSlot, (void*)dObj->resource.Get(),
                (void*)dObj->sourceTexture, dObj->mappedPtr, (long long)dObj->size);
        }
        // P44 诊断：设备移除原因。若此前 GPU 已挂（TDR/页错误），后续任意
        // D3D12 调用都会被调试层报为 CORRUPTION → break。此值可区分两者。
        if (gCtx.device) {
            std::fprintf(stderr, "[dx12] FATAL deviceRemovedReason=0x%08X\n",
                (unsigned)gCtx.device->GetDeviceRemovedReason());
        }
        // P44 诊断：栈回溯（模块名 + RVA）。即使没有 PDB 也能定位到"哪个模块的
        // 哪段代码"；本 DLL 的 RVA 可用同版本 map/PDB 反查函数名。
        void* frames[48];
        USHORT nframes = RtlCaptureStackBackTrace(0, 48, frames, nullptr);
        std::fprintf(stderr, "[dx12] FATAL backtrace: %u frames\n", (unsigned)nframes);
        for (USHORT i = 0; i < nframes; ++i) {
            HMODULE fm = nullptr;
            char fpath[MAX_PATH] = "<unknown>";
            unsigned long long rva = 0;
            if (GetModuleHandleExA(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS |
                                   GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                                   reinterpret_cast<LPCSTR>(frames[i]), &fm)) {
                GetModuleFileNameA(fm, fpath, MAX_PATH);
                rva = (unsigned long long)((uintptr_t)frames[i] - (uintptr_t)fm);
            }
            const char* fb = fpath;
            for (const char* p = fpath; *p; ++p) {
                if (*p == '\\' || *p == '/') fb = p + 1;
            }
            std::fprintf(stderr, "  [%02u] %s+0x%llx\n",
                (unsigned)i, fb, rva);
        }
        std::fflush(stderr);
    }
    return EXCEPTION_EXECUTE_HANDLER;  // 按原行为终止进程
}

// 仅安装一次（进程级）。
void installCrashHandlerOnce() {
    static bool installed = false;
    if (installed) return;
    installed = true;
    SetUnhandledExceptionFilter(&dx12CrashFilter);
}

bool ensureDevice(std::string& errorOut) {
    installCrashHandlerOnce();
    // P6 修复：guard 必须同时校验描述符堆齐备。若上次调用在堆创建中途失败
    // （如 Sampler 堆 4096 超过 D3D12 上限 2048），gCtx.device 已置位但堆为
    // null，此 guard 若只看 device 会短路返回 true，后续 createSampler/
    // createTextureView 解引用 null 堆 → 原生 AV。堆全建成功才视为初始化完成。
    if (gCtx.device && gCtx.srvHeap && gCtx.srvCpuHeap && gCtx.rtvHeap &&
        gCtx.frameRtvHeap && gCtx.dsvHeap && gCtx.samplerHeap && gCtx.drawHeap) return true;

    // 诊断：D3D12 调试层默认**关闭**。调试层会对每次 API 调用做完整状态校验，
    // 实测使绘制热路径每 draw 多出约 3µs（~800ns/命令），是帧率的主要瓶颈之一。
    // 需要排查设备移除 / 描述符越界 / 状态错误时设 DX12_DEBUG_LAYER=1 启用；
    // 再设 DX12_DEBUG_GPU_VALIDATION=1 叠加 GPU-based validation（更慢，实测
    // 开销见 docs/DX12-DEBUG-LAYER-TRIAGE.md）。
    bool debugEnabled = false;
    bool gpuValidationEnabled = false;
    const char* dbgLayerEnv = std::getenv("DX12_DEBUG_LAYER");
    const bool debugRequested = dbgLayerEnv && dbgLayerEnv[0] == '1';
    const char* gpuValEnv = std::getenv("DX12_DEBUG_GPU_VALIDATION");
    const bool gpuValidationRequested = gpuValEnv && gpuValEnv[0] == '1';
    if (gpuValidationRequested && !debugRequested) {
        static bool sLoggedGpuWithoutLayer = false;
        if (!sLoggedGpuWithoutLayer) {
            sLoggedGpuWithoutLayer = true;
            diagLogLine("[dx12-val] DX12_DEBUG_GPU_VALIDATION=1 ignored: it requires "
                        "DX12_DEBUG_LAYER=1 (GPU validation is a debug-layer feature)");
        }
    }
    if (debugRequested) {
        ComPtr<ID3D12Debug> debug;
        const HRESULT dbgHr = D3D12GetDebugInterface(IID_PPV_ARGS(&debug));
        if (SUCCEEDED(dbgHr) && debug) {
            debug->EnableDebugLayer();
            debugEnabled = true;
            if (gpuValidationRequested) {
                // GPU-based validation：优先 ID3D12Debug3（Win10 1809+）。GPU 验证
                // 依赖同步命令队列验证；两者一起开。旧系统退回 ID3D12Debug1。
                ComPtr<ID3D12Debug3> debug3;
                ComPtr<ID3D12Debug1> debug1;
                if (SUCCEEDED(debug.As(&debug3)) && debug3) {
                    debug3->SetEnableSynchronizedCommandQueueValidation(TRUE);
                    debug3->SetEnableGPUBasedValidation(TRUE);
                    gpuValidationEnabled = true;
                } else if (SUCCEEDED(debug.As(&debug1)) && debug1) {
                    debug1->SetEnableGPUBasedValidation(TRUE);
                    gpuValidationEnabled = true;
                } else {
                    diagLogLine("[dx12-val] DX12_DEBUG_GPU_VALIDATION=1 but "
                                "ID3D12Debug3/ID3D12Debug1 unavailable; GPU validation "
                                "NOT enabled");
                }
            }
            diagLogLine("[dx12-val] D3D12 debug layer ENABLED (DX12_DEBUG_LAYER=1, "
                        "gpu_validation=%d) -> messages go to %s",
                gpuValidationEnabled ? 1 : 0, validationLogPath());
        } else {
            // d3d12SDKLayers.dll 不存在时 D3D12GetDebugInterface 失败。按要求只记
            // 一次并继续：验证不可用绝不能让设备创建失败。
            static bool sLoggedLayerAbsent = false;
            if (!sLoggedLayerAbsent) {
                sLoggedLayerAbsent = true;
                diagLogLine("[dx12-val] DX12_DEBUG_LAYER=1 but D3D12GetDebugInterface "
                            "failed (%s) — debug layer absent; continuing WITHOUT validation",
                    hrText(dbgHr).c_str());
            }
        }
    }

    const D3D_FEATURE_LEVEL levels[] = {
        // P66：优先请求 FL 12_2（DX12 Ultimate：DXR 1.0/1.1、Mesh Shader、VRS、
        // Sampler Feedback 全特性）。不支持时逐级回退，行为与之前一致。
        D3D_FEATURE_LEVEL_12_2,
        D3D_FEATURE_LEVEL_12_1, D3D_FEATURE_LEVEL_12_0,
        D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0,
    };
    // DRED settings are consumed by the runtime AT DEVICE CREATION, so this must
    // happen before the first D3D12CreateDevice below.
    enableDredIfRequested();
    ComPtr<ID3D12Device> device;
    HRESULT lastCreateHr = E_FAIL;
    for (auto level : levels) {
        lastCreateHr = D3D12CreateDevice(nullptr, level, IID_PPV_ARGS(&device));
        if (SUCCEEDED(lastCreateHr)) {
            gCtx.featureLevel = level;
            break;
        }
    }
    if (!device && debugEnabled) {
        // 调试层已启用但设备创建失败（例如层与当前 WDDM/驱动不兼容）。回退到
        // 无调试层重试，并明确记录——本次会话将没有验证消息。
        diagLogLine("[dx12-val] D3D12CreateDevice failed with debug layer (%s); "
                    "retrying WITHOUT the layer (validation disabled for this session)",
            hrText(lastCreateHr).c_str());
        debugEnabled = false;
        gpuValidationEnabled = false;
        for (auto level : levels) {
            lastCreateHr = D3D12CreateDevice(nullptr, level, IID_PPV_ARGS(&device));
            if (SUCCEEDED(lastCreateHr)) {
                gCtx.featureLevel = level;
                break;
            }
        }
    }
    if (!device) {
        errorOut = "D3D12CreateDevice failed at all feature levels (" +
                   hrText(lastCreateHr) + ")";
        return false;
    }
    gCtx.device = device;
    gCtx.adapterName = queryAdapterName(device.Get());
    // 538 归因 / CASE-0003: names are read by the debug layer AND by DRED page-fault
    // allocation nodes, so enable them for DRED sessions as well (debug layer off).
    // The name string formatting cost is acceptable on the diagnostic/factory lane.
    const char* dredEnv = std::getenv("DX12_DRED");
    gDebugObjectNames = debugEnabled || (dredEnv && dredEnv[0] == '1');
    // 验证会话从设备创建成功开始：独立文件 + 去重计数（见文件头的设计说明）。
    if (debugEnabled) {
        if (!validationBeginSession(gpuValidationEnabled)) {
            diagLogLine("[dx12-val] validation sink open FAILED (%s); layer stays on "
                        "but validation messages will NOT be recorded", validationLogPath());
        } else {
            diagLogLine("[dx12-val] session begin: adapter=%s FL=%d gpu_validation=%d sink=%s",
                gCtx.adapterName.c_str(), (int)gCtx.featureLevel,
                gpuValidationEnabled ? 1 : 0, validationLogPath());
        }
    }
    // NGX（DLSS）接入层：记录设备并在已配置 App ID 时尝试初始化。
    // 未配置时只写一条日志，不改变任何渲染路径。
    // 1328 attribution: bracket the NGX init call — an SDK-internal
    // CreateCommittedResource on our device is a candidate for the one residual
    // "buffer created in UNORDERED_ACCESS state" warning (see §7 open items).
    diagLogLine("dx12-device: ngxInitForDevice begin (1328 attribution)");
    ngxInitForDevice(device.Get());
    diagLogLine("dx12-device: ngxInitForDevice done (1328 attribution)");
    // P66：探测 DX12 Ultimate（FL 12_2）能力。这一步只做查询，不改变任何渲染路径；
    // 目的是确认 DXR / Mesh Shader / VRS / Sampler Feedback 是否可用，为后续
    // 光线追踪实验提供入口（ID3D12Device5）。
    {
        D3D12_FEATURE_DATA_D3D12_OPTIONS5 opts5{};
        if (SUCCEEDED(device->CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS5,
                &opts5, sizeof(opts5)))) {
            gCtx.raytracingTier = (int)opts5.RaytracingTier;
        }
        D3D12_FEATURE_DATA_D3D12_OPTIONS7 opts7{};
        if (SUCCEEDED(device->CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS7,
                &opts7, sizeof(opts7)))) {
            gCtx.meshShaderTier = (int)opts7.MeshShaderTier;
            gCtx.samplerFeedbackTier = (int)opts7.SamplerFeedbackTier;
        }
        // VRS 的能力位在 OPTIONS6（OPTIONS9 是 mesh shader 统计/原子操作等）。
        D3D12_FEATURE_DATA_D3D12_OPTIONS6 opts6{};
        if (SUCCEEDED(device->CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS6,
                &opts6, sizeof(opts6)))) {
            gCtx.vrsTier = (int)opts6.VariableShadingRateTier;
        }
        if (gCtx.raytracingTier >= (int)D3D12_RAYTRACING_TIER_1_0) {
            device.As(&gCtx.device5);
        }
        int fl = (int)gCtx.featureLevel;
        // MeshShaderTier: 0=不支持 / 10=Tier 1；SamplerFeedbackTier: 0 / 90(0.9) / 100(1.0)。
        const char* meshText = gCtx.meshShaderTier > 0 ? "1" : "none";
        const char* sfText = gCtx.samplerFeedbackTier >= 100 ? "1.0"
                           : (gCtx.samplerFeedbackTier >= 90 ? "0.9" : "none");
        dbgLog("device: FL %d_%d, DXR tier %d.%d (device5=%d), mesh shader tier %s, "
               "VRS tier %d, sampler feedback tier %s",
            (fl >> 12) & 0xF, (fl >> 8) & 0xF,
            gCtx.raytracingTier / 10, gCtx.raytracingTier % 10,
            gCtx.device5 ? 1 : 0, meshText, gCtx.vrsTier, sfText);
        if (gCtx.raytracingTier == 0) {
            dbgLog("device: DXR not supported by this adapter/runtime");
        } else if (!gCtx.device5) {
            dbgLog("device: DXR tier %d reported but ID3D12Device5 unavailable",
                gCtx.raytracingTier);
        }
    }
    // 存储与 device 绑定的 DXGI adapter（供 swapchain 创建使用，避免 factory/adapter 不匹配）。
    {
        LUID luid = device->GetAdapterLuid();
        ComPtr<IDXGIFactory4> tmpFactory;
        if (SUCCEEDED(CreateDXGIFactory1(IID_PPV_ARGS(&tmpFactory)))) {
            tmpFactory->EnumAdapterByLuid(luid, IID_PPV_ARGS(&gCtx.adapter));
        }
    }
    // 取 InfoQueue（调试层启用后可用）用于设备移除时回读验证消息。
    if (debugEnabled) {
        if (FAILED(device->QueryInterface(IID_PPV_ARGS(&gCtx.infoQueue)))) {
            gCtx.infoQueue = nullptr;
        }
        // P44 诊断：注册同步消息回调。调试层对 CORRUPTION 级消息默认 break
        // （RaiseException → 崩溃），轮询 InfoQueue 拿不到那条消息；同步回调
        // 能在抛异常前把确切的错误描述写入日志。
        if (gCtx.infoQueue) {
            ComPtr<ID3D12InfoQueue1> iq1;
            if (SUCCEEDED(gCtx.infoQueue.As(&iq1)) && iq1) {
                if (FAILED(iq1->RegisterMessageCallback(&dx12DebugMessageCallback,
                        D3D12_MESSAGE_CALLBACK_FLAG_NONE, nullptr, &gInfoQueueCookie))) {
                    diagLogLine("[dx12-val] InfoQueue1::RegisterMessageCallback failed; "
                                "falling back to per-frame InfoQueue polling");
                } else {
                    gInfoQueueCallbackRegistered = true;
                    dbgLogInfo("infoQueue: message callback registered cookie=%lu",
                        (unsigned long)gInfoQueueCookie);
                }
            }
            // 回调注册前（设备/队列/堆创建阶段）累积的消息补记一次，然后清空。
            dumpInfoQueueMessages(/*forceRecord=*/true);
        } else {
            diagLogLine("[dx12-val] ID3D12InfoQueue unavailable despite debug layer; "
                        "no validation messages can be recorded");
        }
    }

    // 命令队列（P3 提交用）
    D3D12_COMMAND_QUEUE_DESC qd{};
    qd.Type = D3D12_COMMAND_LIST_TYPE_DIRECT;
    if (FAILED(device->CreateCommandQueue(&qd, IID_PPV_ARGS(&gCtx.queue)))) {
        errorOut = "CreateCommandQueue failed";
        return false;
    }
    // 时间戳频率（DeviceInfo.timestampPeriod = 1/freq 用）；失败则保持 0。
    gCtx.queue->GetTimestampFrequency(&gCtx.timestampFrequency);

    // P6：全局队列 fence（createFence token 用，见 waitForQueueFenceValue）。
    if (FAILED(device->CreateFence(0, D3D12_FENCE_FLAG_NONE, IID_PPV_ARGS(&gCtx.queueFence)))) {
        errorOut = "CreateFence(queue) failed";
        return false;
    }

    // 描述符堆
    if (!createHeap(device.Get(), D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            kSrvHeapSize, D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, gCtx.srvHeap) ||
        // P6：SRV 的 CPU-only 镜像堆（CopyDescriptorsSimple 复制源必须非
        // SHADER_VISIBLE；texture view 的 cpuHandle 指向这里）
        !createHeap(device.Get(), D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            kSrvHeapSize, D3D12_DESCRIPTOR_HEAP_FLAG_NONE, gCtx.srvCpuHeap) ||
        !createHeap(device.Get(), D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
            kRtvHeapSize, D3D12_DESCRIPTOR_HEAP_FLAG_NONE, gCtx.rtvHeap) ||
        // P24：帧级瞬态 RTV 专用堆（与 backbuffer 持久 RTV 分离，见 beginRenderPass）
        !createHeap(device.Get(), D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
            kFrameRtvHeapSize, D3D12_DESCRIPTOR_HEAP_FLAG_NONE, gCtx.frameRtvHeap) ||
        !createHeap(device.Get(), D3D12_DESCRIPTOR_HEAP_TYPE_DSV,
            kDsvHeapSize, D3D12_DESCRIPTOR_HEAP_FLAG_NONE, gCtx.dsvHeap) ||
        !createHeap(device.Get(), D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER,
            kSamplerHeapSize, D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, gCtx.samplerHeap) ||
        // P6：瞬时 draw 描述符堆（ring x4，支持三帧飞行）
        !createHeap(device.Get(), D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            kDrawHeapSize, D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, gCtx.drawHeap)) {
        errorOut = "CreateDescriptorHeap failed";
        return false;
    }
    gCtx.srvInc = device->GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
    gCtx.rtvInc = device->GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV);
    gCtx.dsvInc = device->GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_DSV);
    gCtx.samplerInc = device->GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER);
    gCtx.drawInc = gCtx.srvInc;  // 同属 CBV_SRV_UAV 类型，增量相同

    // P6：ExecuteIndirect 用 command signature
    {
        D3D12_INDIRECT_ARGUMENT_DESC arg{};
        arg.Type = D3D12_INDIRECT_ARGUMENT_TYPE_DRAW_INDEXED;
        D3D12_COMMAND_SIGNATURE_DESC cs{};
        cs.NumArgumentDescs = 1;
        cs.pArgumentDescs = &arg;
        cs.ByteStride = 20;  // indexCount, instanceCount, startIndexLocation, baseVertexLocation, startInstanceLocation
        if (FAILED(device->CreateCommandSignature(&cs, nullptr, IID_PPV_ARGS(&gCtx.cmdSigIndexed)))) {
            errorOut = "CreateCommandSignature(indexed) failed";
            return false;
        }
        arg.Type = D3D12_INDIRECT_ARGUMENT_TYPE_DRAW;
        cs.ByteStride = 16;  // vertexCount, instanceCount, startVertexLocation, startInstanceLocation
        if (FAILED(device->CreateCommandSignature(&cs, nullptr, IID_PPV_ARGS(&gCtx.cmdSigNonIndexed)))) {
            errorOut = "CreateCommandSignature(non-indexed) failed";
            return false;
        }
    }
    return true;
}

// 帧生成资源清理（实现在本文件后部的帧生成模块中）。
void destroyFrameGenResources();

void destroyDevice() {
    dbgLog("destroyDevice: enter");
    if (gCtx.queueFenceEvent) {
        CloseHandle(gCtx.queueFenceEvent);
        gCtx.queueFenceEvent = nullptr;
    }
    // P46：延迟删除队列里的对象现在带 fence 门槛，正常路径会在后续帧被 GPU
    // 追平后释放。进程退出时不会再有后续帧，这里先尽力等 queue fence 追平
    // （最多 1s），再强制释放全部，避免遗留 live object。
    if (gCtx.queue && gCtx.queueFence) {
        UINT64 target = gCtx.queueFenceValue;
        if (gCtx.queueFence->GetCompletedValue() < target) {
            HANDLE evt = CreateEventW(nullptr, FALSE, FALSE, nullptr);
            if (evt) {
                if (SUCCEEDED(gCtx.queueFence->SetEventOnCompletion(target, evt))) {
                    WaitForSingleObject(evt, 1000);
                }
                CloseHandle(evt);
            }
        }
    }
    // 帧生成：历史纹理 / SRV 堆 / 独立 CommandContext 必须在设备销毁前释放，
    // 否则 D3D12 调试层会报 live object。
    destroyFrameGenResources();
    // NGX：必须在 ID3D12Device 释放前关闭，否则 NGX 内部仍持有设备引用。
    ngxShutdown();
    // 进程退出前释放所有延迟删除对象（若此后不再有 submit，pending 不会
    // 被 flush，需在此兜底）。
    flushPendingDeletes(/*force=*/true);
    resetDxrDemo();
    rtResetAll();
    // 验证会话收尾：写最终唯一消息清单 + 按 severity 的总量，然后关闭文件。
    // （客户端保持 in-world 时不会走到这里；周期清单每 30s 已落盘。）
    if (gValidationActive) {
        validationEndSession();
        diagLogLine("[dx12-val] session end (inventory written to %s)", validationLogPath());
    }
    gCtx = DeviceContext{};
    dbgLog("destroyDevice: done");
}

DeviceContext& deviceContextForJni() {
    return gCtx;
}

std::string deviceCapabilities() {
    int fl = (int)gCtx.featureLevel;
    // MeshShaderTier: 0 / 10(Tier 1)；SamplerFeedbackTier: 0 / 90(0.9) / 100(1.0)。
    const char* meshText = gCtx.meshShaderTier > 0 ? "1" : "none";
    const char* sfText = gCtx.samplerFeedbackTier >= 100 ? "1.0"
                       : (gCtx.samplerFeedbackTier >= 90 ? "0.9" : "none");
    char buf[192];
    snprintf(buf, sizeof(buf),
        "featureLevel=%d_%d;raytracing=%d.%d;device5=%d;meshShader=%s;vrs=%d;samplerFeedback=%s",
        (fl >> 12) & 0xF, (fl >> 8) & 0xF,
        gCtx.raytracingTier / 10, gCtx.raytracingTier % 10,
        gCtx.device5 ? 1 : 0, meshText, gCtx.vrsTier, sfText);
    return buf;
}

uintptr_t getDeviceHandle() {
    return reinterpret_cast<uintptr_t>(gCtx.device.Get());
}

uintptr_t getQueueHandle() {
    return reinterpret_cast<uintptr_t>(gCtx.queue.Get());
}

uintptr_t createHiddenWindow(int width, int height) {
    WNDCLASSW wc{};
    wc.lpfnWndProc   = DefWindowProcW;
    wc.hInstance      = GetModuleHandleW(nullptr);
    wc.lpszClassName  = L"Dx12HiddenTest";
    wc.hCursor = LoadCursorW(nullptr, (LPCWSTR)32512);  // IDC_ARROW
    if (!RegisterClassW(&wc)) return 0;
    HWND hwnd = CreateWindowExW(
        WS_EX_APPWINDOW,
        L"Dx12HiddenTest",
        L"DX12 Render Test",
        WS_POPUP,
        0, 0, width, height,
        nullptr, nullptr, GetModuleHandleW(nullptr), nullptr);
    if (!hwnd) { UnregisterClassW(L"Dx12HiddenTest", wc.hInstance); return 0; }
    ShowWindow(hwnd, SW_HIDE);
    UpdateWindow(hwnd);
    return reinterpret_cast<uintptr_t>(hwnd);
}

void destroyHiddenWindow(uintptr_t hwnd) {
    if (hwnd) {
        DestroyWindow(reinterpret_cast<HWND>(hwnd));
        UnregisterClassW(L"Dx12HiddenTest", GetModuleHandleW(nullptr));
    }
}

D3D12_CPU_DESCRIPTOR_HANDLE allocRtvHandle(std::string& err) {
    if (gNextRtv >= kRtvHeapSize) {
        err = "RTV descriptor heap exhausted";
        return D3D12_CPU_DESCRIPTOR_HANDLE{};
    }
    D3D12_CPU_DESCRIPTOR_HANDLE h = gCtx.rtvHeap->GetCPUDescriptorHandleForHeapStart();
    h.ptr += (SIZE_T)gNextRtv * gCtx.rtvInc;
    ++gNextRtv;
    return h;
}

// ---------------------------------------------------------------------------
// 格式映射：官方 GpuFormat ordinal -> DXGI_FORMAT
// 注意：DXGI 无 RGB/RGB16/RGB32 三通道格式，近似为 RGBA（同位数）。
// ---------------------------------------------------------------------------

DXGI_FORMAT toDxgiFormat(int gpuFormat) {
    switch (gpuFormat) {
        case 0:  return DXGI_FORMAT_R8_UNORM;              // R8_UNORM
        case 1:  return DXGI_FORMAT_R8_SNORM;              // R8_SNORM
        case 2:  return DXGI_FORMAT_R8G8_UNORM;            // RG8_UNORM
        case 3:  return DXGI_FORMAT_R8G8_SNORM;            // RG8_SNORM
        case 4:  return DXGI_FORMAT_R8G8B8A8_UNORM;        // RGB8_UNORM (近似)
        case 5:  return DXGI_FORMAT_R8G8B8A8_SNORM;        // RGB8_SNORM (近似)
        case 6:  return DXGI_FORMAT_R8G8B8A8_UNORM;        // RGBA8_UNORM
        case 7:  return DXGI_FORMAT_R8G8B8A8_SNORM;        // RGBA8_SNORM
        case 8:  return DXGI_FORMAT_R16_UNORM;             // R16_UNORM
        case 9:  return DXGI_FORMAT_R16_SNORM;             // R16_SNORM
        case 10: return DXGI_FORMAT_R16G16_UNORM;          // RG16_UNORM
        case 11: return DXGI_FORMAT_R16G16_SNORM;          // RG16_SNORM
        case 12: return DXGI_FORMAT_R16G16B16A16_UNORM;    // RGB16_UNORM (近似)
        case 13: return DXGI_FORMAT_R16G16B16A16_SNORM;    // RGB16_SNORM (近似)
        case 14: return DXGI_FORMAT_R16G16B16A16_UNORM;    // RGBA16_UNORM
        case 15: return DXGI_FORMAT_R16G16B16A16_SNORM;    // RGBA16_SNORM
        case 16: return DXGI_FORMAT_R8_UINT;               // R8_UINT
        case 17: return DXGI_FORMAT_R8_SINT;               // R8_SINT
        case 18: return DXGI_FORMAT_R8G8_UINT;             // RG8_UINT
        case 19: return DXGI_FORMAT_R8G8_SINT;             // RG8_SINT
        case 20: return DXGI_FORMAT_R8G8B8A8_UINT;         // RGB8_UINT (近似)
        case 21: return DXGI_FORMAT_R8G8B8A8_SINT;         // RGB8_SINT (近似)
        case 22: return DXGI_FORMAT_R8G8B8A8_UINT;         // RGBA8_UINT
        case 23: return DXGI_FORMAT_R8G8B8A8_SINT;         // RGBA8_SINT
        case 24: return DXGI_FORMAT_R16_UINT;              // R16_UINT
        case 25: return DXGI_FORMAT_R16_SINT;              // R16_SINT
        case 26: return DXGI_FORMAT_R16G16_UINT;           // RG16_UINT
        case 27: return DXGI_FORMAT_R16G16_SINT;           // RG16_SINT
        case 28: return DXGI_FORMAT_R16G16B16A16_UINT;     // RGB16_UINT (近似)
        case 29: return DXGI_FORMAT_R16G16B16A16_SINT;     // RGB16_SINT (近似)
        case 30: return DXGI_FORMAT_R16G16B16A16_UINT;     // RGBA16_UINT
        case 31: return DXGI_FORMAT_R16G16B16A16_SINT;     // RGBA16_SINT
        case 32: return DXGI_FORMAT_R32_UINT;              // R32_UINT
        case 33: return DXGI_FORMAT_R32_SINT;              // R32_SINT
        case 34: return DXGI_FORMAT_R32G32_UINT;           // RG32_UINT
        case 35: return DXGI_FORMAT_R32G32_SINT;           // RG32_SINT
        case 36: return DXGI_FORMAT_R32G32B32A32_UINT;     // RGB32_UINT (近似)
        case 37: return DXGI_FORMAT_R32G32B32A32_SINT;     // RGB32_SINT (近似)
        case 38: return DXGI_FORMAT_R32G32B32A32_UINT;     // RGBA32_UINT
        case 39: return DXGI_FORMAT_R32G32B32A32_SINT;     // RGBA32_SINT
        case 40: return DXGI_FORMAT_R16_FLOAT;             // R16_FLOAT
        case 41: return DXGI_FORMAT_R16G16_FLOAT;          // RG16_FLOAT
        case 42: return DXGI_FORMAT_R16G16B16A16_FLOAT;    // RGB16_FLOAT (近似)
        case 43: return DXGI_FORMAT_R16G16B16A16_FLOAT;    // RGBA16_FLOAT
        case 44: return DXGI_FORMAT_R32_FLOAT;             // R32_FLOAT
        case 45: return DXGI_FORMAT_R32G32_FLOAT;          // RG32_FLOAT
        case 46: return DXGI_FORMAT_R32G32B32_FLOAT;    // RGB32_FLOAT (12B)
        case 47: return DXGI_FORMAT_R32G32B32A32_FLOAT; // RGBA32_FLOAT (16B)
        case 48: return DXGI_FORMAT_R10G10B10A2_UNORM;     // RGB10A2_UNORM
        case 49: return DXGI_FORMAT_R10G10B10A2_UINT;      // RGB10A2_UINT
        case 50: return DXGI_FORMAT_R11G11B10_FLOAT;       // RG11B10_FLOAT
        case 51: return DXGI_FORMAT_D32_FLOAT;             // D32_FLOAT
        case 52: return DXGI_FORMAT_D32_FLOAT_S8X24_UINT;  // D32_FLOAT_S8_UINT
        case 53: return DXGI_FORMAT_D24_UNORM_S8_UINT;     // D24_UNORM_S8_UINT
        case 54: return DXGI_FORMAT_D16_UNORM;             // D16_UNORM
        case 55: return DXGI_FORMAT_UNKNOWN;               // S8_UINT (无独立格式)
        default: return DXGI_FORMAT_UNKNOWN;
    }
}

// 顶点输入布局格式：RGB32_* 使用精确三分量格式。
// R32G32B32_FLOAT/UINT/SINT 在 D3D11/D3D12 中都是合法的顶点输入格式
// （仅不能用于纹理/RT 采样）。P25 fix：此前把 RGB32_FLOAT 加宽成 RGBA32_FLOAT，
// 导致 POSITION 元素吃掉 16 字节（offset0-15），与 offset=12 的 TEXCOORD 重叠，
// position.w 读到 TEXCOORD/未初始化内存 → NaN → 齐次裁剪丢弃全部三角形 → 黑屏。
// 用精确三分量后 D3D12 自动为 HLSL float4 语义补 w=1.0。
DXGI_FORMAT toDxgiVertexFormat(int gpuFormat) {
    switch (gpuFormat) {
        case 36: return DXGI_FORMAT_R32G32B32_UINT;     // RGB32_UINT (12B)
        case 37: return DXGI_FORMAT_R32G32B32_SINT;     // RGB32_SINT (12B)
        case 45: return DXGI_FORMAT_R32G32_FLOAT;     // RG32_FLOAT (8B)
        case 46: return DXGI_FORMAT_R32G32B32_FLOAT;  // RGB32_FLOAT (12B)
        default: return toDxgiFormat(gpuFormat);
    }
}

namespace {

// 是否有 depth 面（官方 GpuFormat.hasDepthAspect）
bool hasDepthAspect(int fmt) { return fmt == 51 || fmt == 52 || fmt == 53 || fmt == 54; }

D3D12_HEAP_TYPE pickBufferHeapType(int usage) {
    if (usage & 2) return D3D12_HEAP_TYPE_UPLOAD;     // MAP_WRITE → CPU 直接写入
    if (usage & 1) return D3D12_HEAP_TYPE_READBACK;   // MAP_READ（无 MAP_WRITE）→ CPU 直接读回
    return D3D12_HEAP_TYPE_DEFAULT;                   // uniform/vertex → GPU 专属，copy 上传
}

D3D12_RESOURCE_STATES initialStateFor(D3D12_HEAP_TYPE heap) {
    switch (heap) {
        case D3D12_HEAP_TYPE_UPLOAD:   return D3D12_RESOURCE_STATE_GENERIC_READ;
        case D3D12_HEAP_TYPE_READBACK: return D3D12_RESOURCE_STATE_COPY_DEST;
        default:                       return D3D12_RESOURCE_STATE_COMMON;
    }
}

D3D12_RESOURCE_FLAGS textureFlags(int usage, int format) {
    D3D12_RESOURCE_FLAGS flags = D3D12_RESOURCE_FLAG_NONE;
    if (usage & 8) {  // RENDER_ATTACHMENT
        flags |= hasDepthAspect(format) ? D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL
                                        : D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET;
    }
    // P68：光影包的自定义位 32 = UAV（光追 pass 的 RWTexture2D 输出目标）。
    // 原版 GpuTexture 没有 UAV 概念，这里复用其 usage 位域的空闲位。
    if (usage & 32) {
        flags |= D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
    }
    return flags;
}

}  // namespace

// ---------------------------------------------------------------------------
// 资源创建
// ---------------------------------------------------------------------------

Dx12Object* createTexture(int usage, int format, int width, int height,
    int depthOrLayers, int mipLevels, std::string& err) {
    std::string e;
    if (!ensureDevice(e)) { err = e; return nullptr; }

    DXGI_FORMAT dxgi = toDxgiFormat(format);
    if (dxgi == DXGI_FORMAT_UNKNOWN) { err = "unsupported format ordinal " + std::to_string(format); return nullptr; }

    // usage 位 64 = 3D 体积纹理（光影包的 sampler3D 噪声卷）。原版 GpuTexture 的
    // 位域里没有这个语义，这里复用空闲位：Dimension 切 TEXTURE3D，depthOrLayers
    // 直接作为深度（不是数组层）。
    const bool isVolume = (usage & 64) != 0;
    D3D12_RESOURCE_DESC desc{};
    desc.Dimension = isVolume ? D3D12_RESOURCE_DIMENSION_TEXTURE3D
                              : D3D12_RESOURCE_DIMENSION_TEXTURE2D;
    desc.Width = std::max(1u, (UINT)width);
    desc.Height = std::max(1u, (UINT)height);
    desc.DepthOrArraySize = std::max(1u, (UINT)depthOrLayers);
    desc.MipLevels = std::max(1u, (UINT)mipLevels);
    desc.Format = dxgi;
    desc.SampleDesc.Count = 1;
    desc.Flags = textureFlags(usage, format);

    D3D12_HEAP_PROPERTIES heap{};
    heap.Type = D3D12_HEAP_TYPE_DEFAULT;

    auto obj = std::make_unique<Dx12Object>();
    obj->kind = Dx12Object::Kind::Texture;
    obj->usage = usage;
    obj->size = (long long)desc.Width * desc.Height * (isVolume ? desc.DepthOrArraySize : 1);
    obj->dxgiFormat = dxgi;
    // 调试层 WARNING 820/821：对"创建时未提供优化 clear 值"的 RT/DS 资源做
    // ClearRenderTargetView/ClearDepthStencilView 会走较慢路径。提供一个与
    // 资源格式一致的 D3D12_CLEAR_VALUE 即可消除；该字段只是性能提示，不改变
    // 资源内容或状态（实际 clear 值仍由每次 Clear*View 调用决定）。
    D3D12_CLEAR_VALUE optimizedClear{};
    const D3D12_CLEAR_VALUE* pOptimizedClear = nullptr;
    if (desc.Flags & D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET) {
        optimizedClear.Format = dxgi;
        optimizedClear.Color[0] = 0.0f;
        optimizedClear.Color[1] = 0.0f;
        optimizedClear.Color[2] = 0.0f;
        optimizedClear.Color[3] = 0.0f;
        pOptimizedClear = &optimizedClear;
    } else if (desc.Flags & D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL) {
        optimizedClear.Format = dxgi;
        optimizedClear.DepthStencil.Depth = 0.0f;  // reverse-Z：远平面
        optimizedClear.DepthStencil.Stencil = 0;
        pOptimizedClear = &optimizedClear;
    }
    HRESULT hr = gCtx.device->CreateCommittedResource(
        &heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON,
        pOptimizedClear, IID_PPV_ARGS(&obj->resource));
    if (FAILED(hr)) {
        err = "CreateCommittedResource(texture): " + hrText(hr);
        if (hr == DXGI_ERROR_DEVICE_REMOVED || hr == DXGI_ERROR_DEVICE_RESET ||
            hr == DXGI_ERROR_DEVICE_HUNG) {
            err += " — " + deviceStatusText();
        }
        return nullptr;
    }
    // P6 诊断：只打印 RENDER_ATTACHMENT（usage & 8）纹理——GUI 中间渲染目标/
    // 主场景 RT 都带此标志，blit 源纹理也在其中（定位 54EE180 之类 handle）。
    // ERROR 538 归因：调试层会话里给纹理命名（dims/fmt/usage/序号），并给
    // RENDER_ATTACHMENT 纹理写一条创建记录，让验证消息里的对象能回查到来源。
    const unsigned long long texSerial = ++gTextureSerial;
    setDebugNameUtf8(obj->resource.Get(),
        "dx12-tex#%llu %ux%u fmt=%d usage=0x%x mips=%u layers=%u",
        texSerial, (unsigned)desc.Width, (unsigned)desc.Height, format, usage,
        (unsigned)desc.MipLevels, (unsigned)desc.DepthOrArraySize);
    if (gDebugObjectNames && (usage & 8)) {
        diagLogLine("dx12-device: RTTEX#%llu created %ux%u fmt=%d usage=0x%x mips=%u layers=%u",
            texSerial, (unsigned)desc.Width, (unsigned)desc.Height, format, usage,
            (unsigned)desc.MipLevels, (unsigned)desc.DepthOrArraySize);
    }
    if (usage & 8) {
        dbgLogInfo("createTexture: RTA handle=%p w=%d h=%d layers=%d mips=%d fmt=%d usage=0x%x",
            (void*)obj.get(), width, height, depthOrLayers, mipLevels, format, usage);
    }
    if (usage & 16) {  // CUBEMAP_COMPATIBLE
        dbgLog("createTexture: CUBE handle=%p w=%d h=%d layers=%d mips=%d fmt=%d usage=0x%x",
            (void*)obj.get(), width, height, depthOrLayers, mipLevels, format, usage);
    }
    return obj.release();
}

Dx12Object* createBuffer(int usage, long long size, std::string& err) {
    std::string e;
    if (!ensureDevice(e)) { err = e; return nullptr; }
    if (size <= 0) { err = "buffer size must be positive"; return nullptr; }

    D3D12_HEAP_TYPE heapType = pickBufferHeapType(usage);
    // P69：UAV buffer（compute 写入的顶点/计数缓冲）。DEFAULT 堆才允许 UAV。
    D3D12_RESOURCE_FLAGS bufferFlags =
        (usage & kBufferUsageUav) ? D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
                                  : D3D12_RESOURCE_FLAG_NONE;

    // P60：优先复用池中 (heapType, 容量) 完全匹配的空闲 buffer，跳过
    // CreateCommittedResource（D3D12 最小分配粒度 64KB + DEFAULT 堆零初始化）。
    // 池内对象均为 fence 已覆盖（GPU 不再引用）者，复用安全。
    const UINT64 alignedSize = ((UINT64)size + 255ULL) & ~255ULL;
    if (Dx12Object* reused = takePooledBuffer(heapType, alignedSize, bufferFlags)) {
        reused->usage = usage;
        reused->size = size;
        reused->mappedPtr = nullptr;
        DBG_LOG_DEBUG("createBuffer: reused pooled buffer size=%lld usage=0x%x",
            (long long)size, usage);
        return reused;
    }

    D3D12_HEAP_PROPERTIES heap{};
    heap.Type = heapType;

    D3D12_RESOURCE_DESC desc{};
    desc.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER;
    // P6：统一 256 对齐分配（D3D12 资源分配粒度本就 64KB，无额外浪费），
    // 保证任意 uniform 切片的 CBV（SizeInBytes 向上取整 256）不越界。
    desc.Width = alignedSize;
    desc.Height = 1;
    desc.DepthOrArraySize = 1;
    desc.MipLevels = 1;
    desc.SampleDesc.Count = 1;
    desc.Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR;
    desc.Flags = bufferFlags;

    auto obj = std::make_unique<Dx12Object>();
    obj->kind = Dx12Object::Kind::Buffer;
    obj->usage = usage;
    obj->size = size;
    obj->heapType = heapType;
    HRESULT hr = gCtx.device->CreateCommittedResource(
        &heap, D3D12_HEAP_FLAG_NONE, &desc, initialStateFor(heapType),
        nullptr, IID_PPV_ARGS(&obj->resource));
    if (FAILED(hr)) {
        err = "CreateCommittedResource(buffer): " + hrText(hr);
        if (hr == DXGI_ERROR_DEVICE_REMOVED || hr == DXGI_ERROR_DEVICE_RESET ||
            hr == DXGI_ERROR_DEVICE_HUNG) {
            err += " — " + deviceStatusText();
        }
        return nullptr;
    }
    // 538/646 归因：调试层会话里给 buffer 命名（验证消息里的对象可回查）。
    setDebugNameUtf8(obj->resource.Get(), "dx12-buf#%llu %lluB usage=0x%x heap=%d",
        ++gBufferSerial, (unsigned long long)size, usage, (int)heapType);
    // 1328 归因：调试层会话里记录前 12 次 buffer 创建的 heap/初始状态。修复后
    // 合法的 buffer 创建一定是 COMMON（DEFAULT）或 GENERIC_READ(COPY_DEST)（UPLOAD/
    // READBACK）；若调试层仍报 "Ignoring InitialState UNORDERED_ACCESS"，这条线能证明
    // 它不来自 createBuffer()。
    if (gDebugObjectNames) {
        static std::atomic<int> sBufDbgCount{0};
        const int dbgIndex = sBufDbgCount.fetch_add(1);
        if (dbgIndex < 12) {
            diagLogLine("dx12-device: createBuffer#%d %lldB heap=%d usage=0x%x "
                        "initial=0x%x (1328 attribution)",
                dbgIndex, (long long)size, (int)heapType, usage,
                (unsigned)initialStateFor(heapType));
        }
    }
    return obj.release();
}

Dx12Object* createSampler(int addressU, int addressV, int minFilter,
    int magFilter, int maxAnisotropy, float maxLod, std::string& err) {
    std::string e;
    if (!ensureDevice(e)) { err = e; return nullptr; }

    D3D12_SAMPLER_DESC desc{};
    // address: 0=REPEAT(WRAP), 1=CLAMP_TO_EDGE(CLAMP)
    desc.AddressU = (addressU == 0) ? D3D12_TEXTURE_ADDRESS_MODE_WRAP : D3D12_TEXTURE_ADDRESS_MODE_CLAMP;
    desc.AddressV = (addressV == 0) ? D3D12_TEXTURE_ADDRESS_MODE_WRAP : D3D12_TEXTURE_ADDRESS_MODE_CLAMP;
    desc.AddressW = D3D12_TEXTURE_ADDRESS_MODE_CLAMP;
    desc.ComparisonFunc = D3D12_COMPARISON_FUNC_NEVER;
    desc.MinLOD = 0.0f;
    desc.MaxLOD = maxLod > 0.0f ? maxLod : 16.0f;
    if (maxAnisotropy > 1) {
        desc.Filter = D3D12_FILTER_ANISOTROPIC;
        desc.MaxAnisotropy = (UINT)maxAnisotropy;
    } else {
        bool linear = (minFilter == 1) || (magFilter == 1);
        desc.Filter = linear ? D3D12_FILTER_MIN_MAG_MIP_LINEAR : D3D12_FILTER_MIN_MAG_MIP_POINT;
    }

    int slot = allocSamplerSlot(err);
    if (slot < 0) { return nullptr; }
    D3D12_CPU_DESCRIPTOR_HANDLE cpu = gCtx.samplerHeap->GetCPUDescriptorHandleForHeapStart();
    cpu.ptr += (SIZE_T)slot * gCtx.samplerInc;
    D3D12_GPU_DESCRIPTOR_HANDLE gpu = gCtx.samplerHeap->GetGPUDescriptorHandleForHeapStart();
    gpu.ptr += (SIZE_T)slot * gCtx.samplerInc;

    gCtx.device->CreateSampler(&desc, cpu);

    auto obj = std::make_unique<Dx12Object>();
    obj->kind = Dx12Object::Kind::Sampler;
    obj->cpuHandle = cpu;
    obj->gpuHandle = gpu;
    obj->descSlot = slot;  // 销毁时归还 sampler 槽位
    return obj.release();
}

Dx12Object* createTextureView(Dx12Object* texture, int baseMipLevel,
    int mipLevels, std::string& err) {
    std::string e;
    if (!ensureDevice(e)) { err = e; return nullptr; }
    if (!texture || texture->kind != Dx12Object::Kind::Texture) {
        err = "createTextureView: invalid texture handle"; return nullptr;
    }
    // P29：放宽 TEXTURE_BINDING 硬校验。深度/自绘纹理可能只有 RENDER_ATTACHMENT
    // 而无 TEXTURE_BINDING（如 GuiItemAtlas 的 depth 图集 usage=9，官方 Vulkan 后端
    // 创建 view 时不校验 usage），D3D12 对未设 DENY_SHADER_RESOURCE 的资源均可创建
    // SRV，且采样前的状态切换（transitionTo SHADER_RESOURCE）不依赖此位——故降级为
    // 警告而非硬错误，避免 GuiItemAtlas.<init> 渲染崩溃。
    if (!(texture->usage & 4)) {
        dbgLog("createTextureView: texture usage=0x%x lacks TEXTURE_BINDING (fmt=%d) — creating SRV anyway",
            texture->usage, (int)texture->dxgiFormat);
    }

    int slot = allocSrvSlot(err);
    if (slot < 0) { return nullptr; }
    // P6：CPU-only 镜像堆创建描述符（CopyDescriptorsSimple 复制源必须非
    // SHADER_VISIBLE）；同槽位在 SHADER_VISIBLE 堆再创建一份供 GPU 直接引用。
    D3D12_CPU_DESCRIPTOR_HANDLE cpu = gCtx.srvCpuHeap->GetCPUDescriptorHandleForHeapStart();
    cpu.ptr += (SIZE_T)slot * gCtx.srvInc;
    D3D12_CPU_DESCRIPTOR_HANDLE gpuCpu = gCtx.srvHeap->GetCPUDescriptorHandleForHeapStart();
    gpuCpu.ptr += (SIZE_T)slot * gCtx.srvInc;
    D3D12_GPU_DESCRIPTOR_HANDLE gpu = gCtx.srvHeap->GetGPUDescriptorHandleForHeapStart();
    gpu.ptr += (SIZE_T)slot * gCtx.srvInc;

    D3D12_SHADER_RESOURCE_VIEW_DESC srv{};
    // 深度格式（D32_FLOAT/D16_UNORM/D32_FLOAT_S8X24_UINT/D24_UNORM_S8_UINT）
    // 不能直接作为 SRV 格式（调试层：'The format cannot be used with a
    // ShaderResource view'）——需换成同格式族内的只读视图格式（读深度为
    // float/uint），纹理本体仍保持深度格式用于 DSV。
    DXGI_FORMAT viewFormat = texture->resource->GetDesc().Format;
    switch (viewFormat) {
        case DXGI_FORMAT_D32_FLOAT:            viewFormat = DXGI_FORMAT_R32_FLOAT; break;
        case DXGI_FORMAT_D16_UNORM:            viewFormat = DXGI_FORMAT_R16_UNORM; break;
        case DXGI_FORMAT_D32_FLOAT_S8X24_UINT: viewFormat = DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS; break;
        case DXGI_FORMAT_D24_UNORM_S8_UINT:    viewFormat = DXGI_FORMAT_R24_UNORM_X8_TYPELESS; break;
        default: break;
    }
    srv.Format = viewFormat;
    srv.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
    const bool isVolume =
        texture->resource->GetDesc().Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D;
    if (isVolume) {
        // 3D 体积纹理（sampler3D / texture3D）：subresource 只有 mip 维度，
        // SRV 也必须用 Texture3D 描述，否则 D3D12 调试层直接把 view 判为非法。
        srv.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE3D;
        srv.Texture3D.MipLevels = (UINT)std::max(1, mipLevels);
        srv.Texture3D.MostDetailedMip = (UINT)std::max(0, baseMipLevel);
        dbgLog("createTextureView: 3D srv slot=%d fmt=%d mip=%d most=%d depth=%d",
            slot, (int)texture->dxgiFormat, (int)srv.Texture3D.MipLevels,
            (int)srv.Texture3D.MostDetailedMip,
            (int)texture->resource->GetDesc().DepthOrArraySize);
    } else if (texture->usage & 16) {  // CUBEMAP_COMPATIBLE
        srv.ViewDimension = D3D12_SRV_DIMENSION_TEXTURECUBE;
        srv.TextureCube.MipLevels = (UINT)std::max(1, mipLevels);
        srv.TextureCube.MostDetailedMip = (UINT)std::max(0, baseMipLevel);
        dbgLog("createTextureView: CUBE srv slot=%d fmt=%d mip=%d most=%d layers=%d",
            slot, (int)texture->dxgiFormat, (int)srv.TextureCube.MipLevels,
            (int)srv.TextureCube.MostDetailedMip,
            (int)texture->resource->GetDesc().DepthOrArraySize);
    } else {
        srv.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE2D;
        srv.Texture2D.MipLevels = (UINT)std::max(1, mipLevels);
        srv.Texture2D.MostDetailedMip = (UINT)std::max(0, baseMipLevel);
    }
    gCtx.device->CreateShaderResourceView(texture->resource.Get(), &srv, cpu);
    // 同槽位在 SHADER_VISIBLE 堆再创建一份（gpuHandle 供 GPU 直接引用）。
    gCtx.device->CreateShaderResourceView(texture->resource.Get(), &srv, gpuCpu);

    auto obj = std::make_unique<Dx12Object>();
    obj->kind = Dx12Object::Kind::TextureView;
    obj->cpuHandle = cpu;
    obj->gpuHandle = gpu;
    obj->descSlot = slot;  // 销毁时归还 SRV 槽位
    obj->sourceTexture = texture;  // 采样前据此 transition 底层纹理状态
    return obj.release();
}

void destroyObject(Dx12Object* obj) {
    if (!obj) return;
    if (obj->mappedPtr) {
        if (obj->resource) obj->resource->Unmap(0, nullptr);
        obj->mappedPtr = nullptr;
    }
    // P12 诊断：关闭阶段定位用（destroyCommandEncoder 之后的销毁路径原本
    // 全静默，卡死时无法判断 Java 侧 transientMemory/管线缓存关闭进行到哪）。
    DBG_LOG_DEBUG("destroyObject: kind=%d size=%lld", (int)obj->kind, (long long)obj->size);
    // P6：延迟销毁（官方 VulkanGpuBuffer.close() 的 queueForDestroy 语义）。
    // 若资源正被打开的命令列表引用，立即 delete 会在 Close 时报
    // "deleted prior to closing the command list"（E_INVALIDARG）。登记到
    // pending，等所有打开的命令列表提交完成（submitCommandList 同步等待后
    // 调用 flushPendingDeletes）再统一释放。
    // P45 fix：与渲染线程 flushPendingDeletes() 的 swap 互斥（见 gPendingMutex
    // 注释）。此前无锁的 push_back 会在渲染线程遍历期间触发扩容 → 迭代器失效。
    //
    // P46 fix：登记"必须已完成"的 queue fence 值。submitCommandList 每次提交
    // 都会 `++gCtx.queueFenceValue` 并 Signal gCtx.queueFence，所以
    // 「下一次提交的 fence 值」就覆盖了任何可能引用本对象的在飞命令列表。
    //
    // P47 fix（#921 根因）：分两种情况——
    //   - 仍有打开的命令列表：该对象可能被这条未提交的列表引用，而它的提交时刻
    //     未知（可能很多帧之后、fence 值远高于当前）。登记阻塞哨兵值，待所有
    //     打开列表都提交完毕后再回填门槛（见 flushPendingDeletes）。
    //   - 无打开列表：新列表无法再引用它（Java 句柄已销毁），只需等"当前已提交/
    //     正在提交"的所有 GPU 工作完成，即 queueFenceValue+1（+1 覆盖并发中
    //     尚未 Signal 的那次提交，消除 endCommandList 与 ++queueFenceValue 之间的
    //     竞态窗口）。
    UINT64 required = (gOpenListCount > 0)
        ? kFenceBlockedByOpenList
        : (gCtx.queueFenceValue + 1);
    {
        std::lock_guard<std::mutex> lk(gPendingMutex);
        gPendingDeletes.push_back(PendingDelete{obj, required});
    }
}

// ---------------------------------------------------------------------------
// Buffer 映射（对应官方 GpuBuffer.map：read 需 MAP_READ，write 需 MAP_WRITE）
// ---------------------------------------------------------------------------

void* mapBuffer(Dx12Object* buffer, long long offset, long long length,
    bool read, bool write, std::string& err) {
    if (!buffer || buffer->kind != Dx12Object::Kind::Buffer) {
        err = "mapBuffer: invalid buffer handle"; return nullptr;
    }
    if (read && !(buffer->usage & 1)) { err = "mapBuffer: buffer lacks MAP_READ"; return nullptr; }
    if (write && !(buffer->usage & 2)) { err = "mapBuffer: buffer lacks MAP_WRITE"; return nullptr; }
    if (offset < 0 || length < 0 || offset + length > buffer->size) {
        err = "mapBuffer: range out of bounds"; return nullptr;
    }
    if (buffer->heapType != D3D12_HEAP_TYPE_UPLOAD && buffer->heapType != D3D12_HEAP_TYPE_READBACK) {
        err = "mapBuffer: buffer is not host-visible (use MAP_WRITE/MAP_READ usage)"; return nullptr;
    }

    if (!buffer->mappedPtr) {
        void* base = nullptr;
        HRESULT hr = buffer->resource->Map(0, nullptr, &base);
        if (FAILED(hr)) {
            err = "Map: " + hrText(hr);
            // The device being removed surfaces here first (the crash report only had the map
            // HRESULT). Append the removal reason, DRED breadcrumbs and the last validation
            // messages so a post-mortem has the actual cause without a debugger attached.
            if (hr == DXGI_ERROR_DEVICE_REMOVED || hr == DXGI_ERROR_DEVICE_RESET
                || hr == DXGI_ERROR_DEVICE_HUNG) {
                const std::string status = deviceStatusText();
                diagLogLine("[dx12-device] DEVICE LOST at mapBuffer: hr=%s | %s",
                    hrText(hr).c_str(), status.c_str());
                err += " | " + status;
            }
            return nullptr;
        }
        buffer->mappedPtr = base;
    }
    return static_cast<char*>(buffer->mappedPtr) + offset;
}

void unmapBuffer(Dx12Object* buffer) {
    if (!buffer || buffer->kind != Dx12Object::Kind::Buffer) return;
    if (buffer->mappedPtr) {
        buffer->resource->Unmap(0, nullptr);
        buffer->mappedPtr = nullptr;
    }
}

// ---------------------------------------------------------------------------
// 资源层自检：创建 texture/buffer/sampler/view，map 写读验证，再销毁
// ---------------------------------------------------------------------------

std::string runResourceSelfTest() {
    std::string err;
    if (!ensureDevice(err)) return "SELF-TEST FAILED: " + err;
    // WARNING 1328 attribution: the pre-fix inventory had one leftover "buffer created
    // with UNORDERED_ACCESS initial state" at ~44 ms after device creation. Tag each
    // self-test step so a debug session can localise it.
    diagLogLine("dx12-device: self-test begin (1328 attribution)");

    // 1) texture: RGBA8_UNORM(6), 64x64, TEXTURE_BINDING|RENDER_ATTACHMENT
    Dx12Object* tex = createTexture(4 | 8, 6, 64, 64, 1, 1, err);
    if (!tex) return "SELF-TEST FAILED: texture - " + err;
    diagLogLine("dx12-device: self-test step1 texture ok (1328 attribution)");

    // 2) buffer: VERTEX|COPY_DST|MAP_WRITE, 1024
    Dx12Object* buf = createBuffer(32 | 8 | 2, 1024, err);
    if (!buf) { destroyObject(tex); return "SELF-TEST FAILED: buffer - " + err; }
    diagLogLine("dx12-device: self-test step2 buffer ok heap=%d initial=0x%x (1328 attribution)",
        (int)buf->heapType, (unsigned)initialStateFor(buf->heapType));

    // 3) map 写入并读回验证
    void* p = mapBuffer(buf, 0, 1024, false, true, err);
    if (!p) { destroyObject(buf); destroyObject(tex); return "SELF-TEST FAILED: map - " + err; }
    memset(p, 0x5A, 1024);
    bool dataOk = (static_cast<unsigned char*>(p)[0] == 0x5A) &&
                  (static_cast<unsigned char*>(p)[1023] == 0x5A);
    unmapBuffer(buf);

    // 4) sampler: REPEAT/REPEAT, NEAREST/NEAREST, aniso=1, maxLod=16
    Dx12Object* sampler = createSampler(0, 0, 0, 0, 1, 16.0f, err);
    if (!sampler) { destroyObject(buf); destroyObject(tex); return "SELF-TEST FAILED: sampler - " + err; }

    // 5) texture view
    Dx12Object* view = createTextureView(tex, 0, 1, err);
    if (!view) { destroyObject(sampler); destroyObject(buf); destroyObject(tex);
        return "SELF-TEST FAILED: texture view - " + err; }

    std::string result = "SELF-TEST OK (map write/read " + std::string(dataOk ? "verified" : "MISMATCH") + ")";

    destroyObject(view);
    destroyObject(sampler);
    destroyObject(buf);
    destroyObject(tex);
    return result;
}

// ---------------------------------------------------------------------------
// 命令层（P3）
// ---------------------------------------------------------------------------

namespace {

// initialStateFor 已在 P2 资源层匿名 namespace 中定义（同一翻译单元内不得重复）。
//
// ---- D3D12 硬性规则（本工程 S3 类缺陷的唯一判定点）----
// 只有 D3D12_HEAP_TYPE_DEFAULT 的资源可以参与 ResourceBarrier 状态过渡。
// UPLOAD 堆资源永久处于 GENERIC_READ、READBACK 堆永久处于 COPY_DEST——这是它们的
// 创建态，也是唯一合法态；驱动隐式把它们当成"对任何读取/拷贝操作可用"，因此
// CopyBuffer/CopyTexture 的源/目标**不需要**、也**不允许**显式过渡到
// COPY_SOURCE / COPY_DEST。对这类资源发 transition barrier 是规格违反：
// 有调试层时 ID3D12GraphicsCommandList::Close 直接报 ERROR，没有调试层时当前
// AMD/NVIDIA 驱动静默忽略——这正是该缺陷在本机完全不可见的原因。
// 判定集中在 heapAllowsTransition() 一处（被 transitionBufferTo 这个所有 buffer 过渡
// 的唯一入口消费），**不要**再在各调用点自己写 if (heapType == D3D12_HEAP_TYPE_DEFAULT)。
bool heapAllowsTransition(D3D12_HEAP_TYPE heap) {
    return heap == D3D12_HEAP_TYPE_DEFAULT;
}

// from != to 才需要 barrier（堆类型判定见 heapAllowsTransition）。
bool needTransition(D3D12_RESOURCE_STATES from, D3D12_RESOURCE_STATES to) {
    return from != to;
}

// 将 D3D12_RESOURCE_STATES 转为可读名称，用于诊断日志。
// 注意：D3D12_RESOURCE_STATE_PRESENT 和 D3D12_RESOURCE_STATE_COMMON 在此 SDK
// 版本中均为 0（flip model 下等价），不可同时作为独立 case。
static const char* stateNameFor(D3D12_RESOURCE_STATES s) {
    switch (s) {
        case D3D12_RESOURCE_STATE_COMMON:                         return "COMMON";
        case D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER:     return "VB_CB";
        case D3D12_RESOURCE_STATE_INDEX_BUFFER:                   return "IB";
        case D3D12_RESOURCE_STATE_RENDER_TARGET:                  return "RT";
        case D3D12_RESOURCE_STATE_UNORDERED_ACCESS:               return "UA";
        case D3D12_RESOURCE_STATE_DEPTH_WRITE:                    return "DEPTH_W";
        case D3D12_RESOURCE_STATE_DEPTH_READ:                     return "DEPTH_R";
        case D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE:      return "NPSR";
        case D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE:          return "PSR";
        case D3D12_RESOURCE_STATE_STREAM_OUT:                     return "SO";
        case D3D12_RESOURCE_STATE_COPY_DEST:                      return "COPY_D";
        case D3D12_RESOURCE_STATE_COPY_SOURCE:                    return "COPY_S";
        case D3D12_RESOURCE_STATE_RESOLVE_DEST:                   return "RESOLVE_D";
        case D3D12_RESOURCE_STATE_RESOLVE_SOURCE:                 return "RESOLVE_S";
        case D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT:              return "INDIRECT";
        default: return "???";
    }
}

void resourceBarrier(ID3D12GraphicsCommandList* list, ID3D12Resource* res,
    D3D12_RESOURCE_STATES from, D3D12_RESOURCE_STATES to) {
    // D3D12 要求 StateBefore != StateAfter；相同状态发出 barrier 会触发
    // ID3D12CommandList::ResourceBarrier 验证 ERROR（0x80004005）。
    // 此处做保护性跳过，并记录诊断日志。
    if (from == to) {
        DBG_LOG_DEBUG("resourceBarrier: SKIP (from==to=%s) res=%p", stateNameFor(from), (void*)res);
        return;
    }
    D3D12_RESOURCE_BARRIER b{};
    b.Type = D3D12_RESOURCE_BARRIER_TYPE_TRANSITION;
    b.Transition.pResource = res;
    b.Transition.Subresource = D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES;
    b.Transition.StateBefore = from;
    b.Transition.StateAfter = to;
    // P27：resourceBarrier 在加载期可被调用数万次（上传纹理回切 COMMON），
    // 逐条 dbgLog 写文件曾拖死主线程（加载条冻结 4.7s+、窗口未响应）。
    // 降级为 DBG_LOG_DEBUG（DX12_LOG_VERBOSE=1 才输出）。
    DBG_LOG_DEBUG("resourceBarrier: %p %s -> %s", (void*)res, stateNameFor(from), stateNameFor(to));
    list->ResourceBarrier(1, &b);
}

// DXGI_FORMAT -> 每 texel 字节数；**块压缩格式返回"每 4x4 块"的字节数**
// （BC1/BC4 = 8，BC2/3/5/6/7 = 16），不是每 texel。行距绝不能用它直接乘 texel
// 宽度——必须用下面的 rowBytesFor()（S4：旧调用点就是 texel 宽度 * 本函数）。
UINT blockSizeFor(DXGI_FORMAT f) {
    switch (f) {
        case DXGI_FORMAT_R32G32B32A32_TYPELESS:
        case DXGI_FORMAT_R32G32B32A32_FLOAT:
        case DXGI_FORMAT_R32G32B32A32_UINT:
        case DXGI_FORMAT_R32G32B32A32_SINT: return 16;
        case DXGI_FORMAT_R32G32B32_TYPELESS:
        case DXGI_FORMAT_R32G32B32_FLOAT:
        case DXGI_FORMAT_R32G32B32_UINT:
        case DXGI_FORMAT_R32G32B32_SINT: return 12;
        case DXGI_FORMAT_R16G16B16A16_TYPELESS:
        case DXGI_FORMAT_R16G16B16A16_FLOAT:
        case DXGI_FORMAT_R16G16B16A16_UNORM:
        case DXGI_FORMAT_R16G16B16A16_UINT:
        case DXGI_FORMAT_R16G16B16A16_SNORM:
        case DXGI_FORMAT_R16G16B16A16_SINT:
        case DXGI_FORMAT_R32G32_TYPELESS:
        case DXGI_FORMAT_R32G32_FLOAT:
        case DXGI_FORMAT_R32G32_UINT:
        case DXGI_FORMAT_R32G32_SINT:
        case DXGI_FORMAT_D32_FLOAT: return 8;
        case DXGI_FORMAT_R32_FLOAT:
        case DXGI_FORMAT_R32_UINT:
        case DXGI_FORMAT_R32_SINT:
        case DXGI_FORMAT_D32_FLOAT_S8X24_UINT: return 4;
        case DXGI_FORMAT_R8G8B8A8_TYPELESS:
        case DXGI_FORMAT_R8G8B8A8_UNORM:
        case DXGI_FORMAT_R8G8B8A8_UNORM_SRGB:
        case DXGI_FORMAT_R8G8B8A8_UINT:
        case DXGI_FORMAT_R8G8B8A8_SNORM:
        case DXGI_FORMAT_R8G8B8A8_SINT:
        case DXGI_FORMAT_B8G8R8A8_UNORM:
        case DXGI_FORMAT_B8G8R8A8_UNORM_SRGB:
        case DXGI_FORMAT_R16G16_TYPELESS:
        case DXGI_FORMAT_R16G16_FLOAT:
        case DXGI_FORMAT_R16G16_UNORM:
        case DXGI_FORMAT_R16G16_UINT:
        case DXGI_FORMAT_R16G16_SNORM:
        case DXGI_FORMAT_R16G16_SINT:
        case DXGI_FORMAT_D24_UNORM_S8_UINT:
        case DXGI_FORMAT_R10G10B10A2_UNORM:
        case DXGI_FORMAT_R11G11B10_FLOAT: return 4;
        case DXGI_FORMAT_R16_FLOAT:
        case DXGI_FORMAT_R16_UNORM:
        case DXGI_FORMAT_R16_UINT:
        case DXGI_FORMAT_R16_SNORM:
        case DXGI_FORMAT_R16_SINT:
        case DXGI_FORMAT_R8G8_TYPELESS:
        case DXGI_FORMAT_R8G8_UNORM:
        case DXGI_FORMAT_R8G8_UINT:
        case DXGI_FORMAT_R8G8_SNORM:
        case DXGI_FORMAT_R8G8_SINT: return 2;
        case DXGI_FORMAT_R8_UNORM:
        case DXGI_FORMAT_R8_UINT:
        case DXGI_FORMAT_R8_SNORM:
        case DXGI_FORMAT_R8_SINT:
        case DXGI_FORMAT_A8_UNORM: return 1;
        case DXGI_FORMAT_BC1_TYPELESS:
        case DXGI_FORMAT_BC1_UNORM:
        case DXGI_FORMAT_BC1_UNORM_SRGB:
        case DXGI_FORMAT_BC4_TYPELESS:
        case DXGI_FORMAT_BC4_UNORM:
        case DXGI_FORMAT_BC4_SNORM: return 8;   // 4x4 块
        case DXGI_FORMAT_BC2_TYPELESS:
        case DXGI_FORMAT_BC2_UNORM:
        case DXGI_FORMAT_BC2_UNORM_SRGB:
        case DXGI_FORMAT_BC3_TYPELESS:
        case DXGI_FORMAT_BC3_UNORM:
        case DXGI_FORMAT_BC3_UNORM_SRGB:
        case DXGI_FORMAT_BC5_TYPELESS:
        case DXGI_FORMAT_BC5_UNORM:
        case DXGI_FORMAT_BC5_SNORM:
        case DXGI_FORMAT_BC6H_TYPELESS:
        case DXGI_FORMAT_BC6H_UF16:
        case DXGI_FORMAT_BC6H_SF16:
        case DXGI_FORMAT_BC7_TYPELESS:
        case DXGI_FORMAT_BC7_UNORM:
        case DXGI_FORMAT_BC7_UNORM_SRGB: return 16;  // 4x4 块
        default: return 4;
    }
}

// 该 DXGI 格式是否为 4x4 块压缩（BC1..BC7）。
bool isBlockCompressedFormat(DXGI_FORMAT f) {
    switch (f) {
        case DXGI_FORMAT_BC1_TYPELESS:
        case DXGI_FORMAT_BC1_UNORM:
        case DXGI_FORMAT_BC1_UNORM_SRGB:
        case DXGI_FORMAT_BC2_TYPELESS:
        case DXGI_FORMAT_BC2_UNORM:
        case DXGI_FORMAT_BC2_UNORM_SRGB:
        case DXGI_FORMAT_BC3_TYPELESS:
        case DXGI_FORMAT_BC3_UNORM:
        case DXGI_FORMAT_BC3_UNORM_SRGB:
        case DXGI_FORMAT_BC4_TYPELESS:
        case DXGI_FORMAT_BC4_UNORM:
        case DXGI_FORMAT_BC4_SNORM:
        case DXGI_FORMAT_BC5_TYPELESS:
        case DXGI_FORMAT_BC5_UNORM:
        case DXGI_FORMAT_BC5_SNORM:
        case DXGI_FORMAT_BC6H_TYPELESS:
        case DXGI_FORMAT_BC6H_UF16:
        case DXGI_FORMAT_BC6H_SF16:
        case DXGI_FORMAT_BC7_TYPELESS:
        case DXGI_FORMAT_BC7_UNORM:
        case DXGI_FORMAT_BC7_UNORM_SRGB:
            return true;
        default:
            return false;
    }
}

// 一个"行"的字节数（CopyTextureRegion footprint 的行距语义单位）。
//   非压缩格式：texel 宽度 * 每 texel 字节数        例：RGBA8 64 宽 = 256
//   块压缩格式：ceil(texel 宽度 / 4) * 每块字节数   例：BC7   64 宽 = 16*16 = 256
// S4：这是修复本次审计 S4 的唯一入口。旧代码是 `rowBytes = w * blockSizeFor(fmt)`，
// 对 BC7 得到 64*16 = 1024（真实 256），行距放大 4 倍；对 BC1 同样是 4 倍。
UINT rowBytesFor(DXGI_FORMAT f, UINT texelWidth) {
    if (texelWidth == 0) return 0;
    const UINT bytesPerUnit = blockSizeFor(f);
    if (!isBlockCompressedFormat(f)) return texelWidth * bytesPerUnit;
    const UINT blocksX = (texelWidth + 3) / 4;  // ceil：末块不满 4 texel 也占一整块
    return blocksX * bytesPerUnit;
}

// 紧凑布局里的"行数"：非压缩格式 = texel 高度；BC 压缩格式 = 块行数 ceil(h/4)。
// 源数据是块数组时，块行数才是真正的行数（footprint 的 Height 仍然是 texel 高度）。
UINT rowCountFor(DXGI_FORMAT f, UINT texelHeight) {
    if (texelHeight == 0) return 0;
    if (!isBlockCompressedFormat(f)) return texelHeight;
    return (texelHeight + 3) / 4;
}

// 向上取整到 align（align 必须是 2 的幂）。
UINT64 alignUp64(UINT64 v, UINT64 align) {
    return (v + align - 1) & ~(align - 1);
}

// 整块直拷（单次 CopyTextureRegion，不带 CPU 重排）是否合法：
//   RowPitch = srcRowBytes 必须是 256 的倍数；源/目标宽度一致；Offset 是 512 的倍数。
// 纯函数（无 D3D 调用），便于 tests/tex-copy-math 里对真实实现做离线校验。
bool packedCopyIsLegal(UINT srcRowBytes, int srcWidth, int copyWidth, UINT64 srcOffset) {
    return (srcRowBytes % D3D12_TEXTURE_DATA_PITCH_ALIGNMENT) == 0
        && srcWidth == copyWidth
        && (srcOffset % (UINT64)D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT) == 0;
}

// 紧凑行 → 256 对齐行距的重排（纯 CPU，无 D3D 调用；tests 直接复用同一实现）。
void repackCompactRows(const void* src, UINT srcRowBytes, void* dst, UINT pitch,
    UINT rowBytes, UINT rows) {
    const char* s = static_cast<const char*>(src);
    char* d = static_cast<char*>(dst);
    for (UINT row = 0; row < rows; ++row) {
        std::memcpy(d + (size_t)row * (size_t)pitch, s + (size_t)row * (size_t)srcRowBytes,
            (size_t)rowBytes);
    }
}

// ---------------------------------------------------------------------------
// S5：紧凑源纹理上传的"重排暂存区"（按命令列表做 512 对齐 bump 分配）。
//
// 尺寸策略：常规请求从一块 1MB 的 UPLOAD 缓冲里切；超过 1MB 的请求单独一块
// （避免一个巨型上传把整块吃掉、造成大面积内部碎片）。所有块登记在
// ctx->packedCopyScratchBlocks，由 releasePackedCopyScratch 在列表结束时整批
// 交给 destroyObject（fence 门控延迟释放）——绝不在这里直接 delete。
// ---------------------------------------------------------------------------
constexpr UINT64 kPackedCopyScratchBlock = 1ull << 20;  // 1MB

Dx12Object* newPackedCopyScratchBlock(CommandContext* ctx, UINT64 size,
    std::string& err) {
    std::string e;
    // usage = MAP_WRITE(2) | COPY_SRC(8) → UPLOAD 堆；512 对齐容量（>512 请求）。
    Dx12Object* block = createBuffer(2 | 8, (long long)alignUp64(size, 512), e);
    if (!block) {
        err = "packedCopy scratch alloc failed: " + e;
        return nullptr;
    }
    ctx->packedCopyScratchBlocks.push_back(block);
    return block;
}

// 预留 size 字节，返回底层资源与块内偏移（偏移恒为 512 的倍数 → 合法
// PlacedFootprint.Offset）。
bool reservePackedCopyScratch(CommandContext* ctx, UINT64 size,
    ID3D12Resource** res, UINT64* offset, std::string& err) {
    if (!ctx || !res || !offset || size == 0) {
        err = "reservePackedCopyScratch: bad args";
        return false;
    }
    const UINT64 aligned = alignUp64(size, 512);
    if (!ctx->packedCopyScratch || size > kPackedCopyScratchBlock) {
        // 超大请求：单独一块，且不改变当前小块的 bump 状态。
        Dx12Object* blk = newPackedCopyScratchBlock(ctx, size > kPackedCopyScratchBlock
            ? size : kPackedCopyScratchBlock, err);
        if (!blk) return false;
        if (size > kPackedCopyScratchBlock) {
            *res = blk->resource.Get();
            *offset = 0;
            return true;
        }
        ctx->packedCopyScratch = blk;
        ctx->packedCopyScratchUsed = 0;
    }
    UINT64 off = alignUp64(ctx->packedCopyScratchUsed, 512);
    if (off + aligned > (UINT64)ctx->packedCopyScratch->size) {
        Dx12Object* blk = newPackedCopyScratchBlock(ctx, kPackedCopyScratchBlock, err);
        if (!blk) return false;
        ctx->packedCopyScratch = blk;
        ctx->packedCopyScratchUsed = 0;
        off = 0;
    }
    ctx->packedCopyScratchUsed = off + aligned;
    *res = ctx->packedCopyScratch->resource.Get();
    *offset = off;
    return true;
}

// 归还本列表的全部暂存块。调用点：endCommandList（正常收尾）、
// beginCommandListWithWait（防御：上一次列表未正常结束）、destroyCommandEncoder。
void releasePackedCopyScratch(CommandContext* ctx) {
    if (!ctx) return;
    for (Dx12Object* b : ctx->packedCopyScratchBlocks) destroyObject(b);
    ctx->packedCopyScratchBlocks.clear();
    ctx->packedCopyScratch = nullptr;
    ctx->packedCopyScratchUsed = 0;
}

// 在指定队列上执行瞬时提交并等待完成（query 读回 / getTimestampNow 用）。
// 等待有界（5s）：GPU 队列卡住时返回错误而不是无限挂起（黑屏无响应根因嫌疑）。
bool flushAndWait(ID3D12CommandList* list, std::string& err) {
    dbgLog("flushAndWait: enter");
    ID3D12CommandList* lists[] = { list };
    gCtx.queue->ExecuteCommandLists(1, lists);
    ComPtr<ID3D12Fence> fence;
    if (FAILED(gCtx.device->CreateFence(0, D3D12_FENCE_FLAG_NONE, IID_PPV_ARGS(&fence)))) {
        err = "flushAndWait: CreateFence failed"; return false;
    }
    UINT64 fv = 1;
    if (FAILED(gCtx.queue->Signal(fence.Get(), fv))) {
        err = "flushAndWait: Signal failed"; return false;
    }
    HANDLE evt = CreateEventW(nullptr, FALSE, FALSE, nullptr);
    if (!evt) { err = "flushAndWait: CreateEvent failed"; return false; }
    while (fence->GetCompletedValue() < fv) {
        fence->SetEventOnCompletion(fv, evt);
        if (WaitForSingleObject(evt, 5000) != WAIT_OBJECT_0) {
            CloseHandle(evt);
            err = "flushAndWait: timed out waiting for queue completion";
            dbgLog("flushAndWait: TIMEOUT (queue stalled)");
            return false;
        }
    }
    CloseHandle(evt);
    dbgLog("flushAndWait: done");
    return true;
}

}  // namespace

// 按本 command list 已跟踪状态把资源过渡到 to。fromInitial 为资源创建时的
// 初始状态（texture=COMMON，buffer=initialStateFor(heapType)）；若本 list 内
// 已跟踪过该资源则以跟踪状态为准。绝不在 list 内回退到 COMMON（D3D12 禁止
// 从已提升状态显式回 COMMON；decay 由命令列表执行完成时隐式处理）。
// beginCommandList 无条件清空 tracking（submit 阻塞等待 GPU 完成，资源已
// 隐式 decay 回 COMMON；此处按初始态开始录制是正确且保守的）。
// 定义在匿名 namespace 之外：transitionTextureTo 供 dx12_surface.cpp 使用。
void transitionTo(CommandContext* ctx, ID3D12Resource* res,
    D3D12_RESOURCE_STATES fromInitial, D3D12_RESOURCE_STATES to) {
    if (!ctx || !res) return;
    auto& m = ctx->resourceState;
    D3D12_RESOURCE_STATES from;
    auto it = m.find(res);
    if (it != m.end()) {
        from = it->second;
    } else {
        from = fromInitial;
        if (!needTransition(from, to)) return;
    }
    if (from == to) return;
    // ERROR 538 归因：把"本 pass 的颜色附件被转出 RENDER_TARGET（且不是收尾的
    // COMMON 回退）"记录下来。下一次使用该 RTV 的 draw 必然触发调试层 ERROR 538
    // （资源处于 0xC0 SRV 状态却被当作 render target）。调试层的 538 只打印对象名，
    // 没有这条线就无法归因；修复后这条线必须不再出现。
    // endRenderPass 的收尾回切 COMMON 发生在 inRenderPass 仍为 1 时，用 to!=COMMON 排除。
    if (ctx->inRenderPass && to != D3D12_RESOURCE_STATE_COMMON &&
        (to & D3D12_RESOURCE_STATE_RENDER_TARGET) == 0) {
        for (Dx12Object* t : ctx->activeColorTargets) {
            if (!t || t->resource.Get() != res) continue;
            static std::mutex sEscMtx;
            static std::unordered_set<const void*> sEscSeen;
            bool first = false;
            {
                std::lock_guard<std::mutex> lk(sEscMtx);
                first = sEscSeen.insert((const void*)res).second;
            }
            if (first) {
                diagLogLine("dx12-device: WARN ACTIVE-RTV-STATE-ESCAPE res=%s %s -> %s "
                    "fence=%llu pipeline=%p inRenderPass=1 : the next draw using this "
                    "RTV will trigger ERROR 538", objectDebugName(t->resource.Get()).c_str(),
                    stateNameFor(from), stateNameFor(to),
                    (unsigned long long)ctx->fenceValue,
                    (void*)ctx->currentPipeline);
            }
            break;
        }
    }
    if (passFlowEnabled()) {
        diagLogLine("dx12-flow: barrier ctx=%p fence=%llu res=%s %s -> %s inPass=%d pipe=%p",
            (void*)ctx, (unsigned long long)ctx->fenceValue, objectDebugName(res).c_str(),
            stateNameFor(from), stateNameFor(to), (int)ctx->inRenderPass,
            (void*)ctx->currentPipeline);
    }
    resourceBarrier(ctx->commandList, res, from, to);
    m[res] = to;
}

// buffer 按跟踪状态过渡（不回落初始状态）。**UPLOAD/READBACK 堆直接跳过**：
// D3D12 不允许对它们发 transition barrier（见 heapAllowsTransition 的说明），
// 而它们本来就对所有读写操作隐式可用，跳过不改变任何实际语义。
// S3：setVertexBuffer / setIndexBuffer / dispatchCompute 的 UAV 循环 / pushDescriptors
// 的 SRV+UAV 绑定全部经由此函数——修复前它们会对 MAP_WRITE staging buffer 发真实
// barrier（调试层报错、当前驱动忽略）。规则集中在这里，调用点不要再各自判断。
void transitionBufferTo(CommandContext* ctx, Dx12Object* buf,
    D3D12_RESOURCE_STATES to) {
    if (!buf || !buf->resource) return;
    if (!heapAllowsTransition(buf->heapType)) {
        // UPLOAD/READBACK 的跟踪态恒为创建态（它们从不进入 resourceState），所以
        // from == to 时本来也不会发 barrier —— 只有"确实会发出非法 barrier"才计数。
        const D3D12_RESOURCE_STATES from = initialStateFor(buf->heapType);
        if (needTransition(from, to)) {
            // 一次性留痕（每种非 DEFAULT 堆最多一条）。走 diagLogLine 的文件 sink：
            // 原生 fprintf(stderr) 不被 Minecraft 日志系统捕获（见 dx12_diag_log.h），
            // 没有调试层时这是唯一能证明"非法 barrier 真的被命中过"的证据。
            // total 是累计抑制次数。
            static bool sLoggedUploadSkip = false;
            static bool sLoggedReadbackSkip = false;
            static long long sIllegalBarriersSuppressed = 0;
            ++sIllegalBarriersSuppressed;
            bool& seen = (buf->heapType == D3D12_HEAP_TYPE_UPLOAD) ? sLoggedUploadSkip
                                                                   : sLoggedReadbackSkip;
            if (!seen) {
                seen = true;
                diagLogLine("dx12-device: transitionBufferTo SKIP illegal barrier on "
                    "non-DEFAULT heap (heap=%d res=%p %s -> %s, suppressed_total=%lld) "
                    "[S3 guard]", (int)buf->heapType, (void*)buf->resource.Get(),
                    stateNameFor(from), stateNameFor(to), sIllegalBarriersSuppressed);
            }
        }
        return;
    }
    transitionTo(ctx, buf->resource.Get(), initialStateFor(buf->heapType), to);
}

// texture 按跟踪状态过渡（初始锚点 COMMON；不回落 COMMON）。
void transitionTextureTo(CommandContext* ctx, Dx12Object* tex,
    D3D12_RESOURCE_STATES to) {
    if (!tex || !tex->resource) return;
    transitionTo(ctx, tex->resource.Get(), D3D12_RESOURCE_STATE_COMMON, to);
}

// 阻塞等待 GPU 队列空闲：Signal 新 fence 并等待其完成。
// 用于销毁 swapchain/设备前，确保 backbuffer 等资源不再被 GPU 使用。
// 等待有界（5s）：队列卡住时返回错误，避免销毁路径无限挂起。
bool deviceWaitIdle(std::string& err) {
    if (!gCtx.device || !gCtx.queue) {
        err = "deviceWaitIdle: device not initialized";
        return false;
    }
    dbgLogDebug("deviceWaitIdle: enter");
    // 关键：先读当前已完成值，再信号一个绝对高于它的值。
    // 原逻辑 fv = ++gCtx.queueFenceValue 存在竞态——若 GPU 已处理到更高的 fence
    // 值（Java 线程在 awaitCompletion 后提交更多帧），fv 会低于已完成值，
    // GetCompletedValue() >= fv 导致 while 循环立即退出，后续 ResizeBuffers
    // 看到 DWM 仍持有 backbuffer 引用而失败（DXGI_ERROR_INVALID_CALL）。
    UINT64 cv = gCtx.queueFence->GetCompletedValue();
    UINT64 fv = cv + 1;
    // 防御：若 fv 已等于或超过 queueFenceValue（说明有并发提交更新了计数器），
    // 继续递增直到 fv > queueFenceValue，保证我们等待的值是尚未被 GPU 处理过的。
    while (fv <= gCtx.queueFenceValue) {
        ++fv;
    }
    if (FAILED(gCtx.queue->Signal(gCtx.queueFence.Get(), fv))) {
        err = "deviceWaitIdle: Signal failed";
        return false;
    }
    HANDLE evt = CreateEventW(nullptr, FALSE, FALSE, nullptr);
    if (!evt) {
        err = "deviceWaitIdle: CreateEvent failed";
        return false;
    }
    while (gCtx.queueFence->GetCompletedValue() < fv) {
        gCtx.queueFence->SetEventOnCompletion(fv, evt);
        if (WaitForSingleObject(evt, 5000) != WAIT_OBJECT_0) {
            CloseHandle(evt);
            err = "deviceWaitIdle: timed out waiting for queue completion";
            dbgLog("deviceWaitIdle: TIMEOUT (queue stalled)");
            return false;
        }
    }
    CloseHandle(evt);
    // 关键：把全局计数器推进到刚等待过的值。否则后续 ++gCtx.queueFenceValue
    // 会复用已被 GPU 完成的 fence 值（计数器回退），导致依赖该值的同步判断
    // 立即通过，资源可能在 GPU 仍使用时被释放。
    if (fv > gCtx.queueFenceValue) gCtx.queueFenceValue = fv;
    dbgLogDebug("deviceWaitIdle: done (waited for fv=%llu)", (unsigned long long)fv);
    return true;
}

CommandContext* createCommandEncoder(std::string& err) {
    if (!ensureDevice(err)) return nullptr;
    DBG_LOG_DEBUG("createCommandEncoder: enter");
    auto ctx = std::make_unique<CommandContext>();
    for (int i = 0; i < 3; ++i) {
        if (FAILED(gCtx.device->CreateCommandAllocator(
                D3D12_COMMAND_LIST_TYPE_DIRECT, IID_PPV_ARGS(&ctx->allocators[i])))) {
            err = "createCommandEncoder: CreateCommandAllocator failed"; return nullptr;
        }
    }
    // P55：创建 3 条 command list，与 3 个 allocator 一一对应（多帧飞行）。
    for (int i = 0; i < 3; ++i) {
        if (FAILED(gCtx.device->CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT,
                ctx->allocators[i].Get(), nullptr, IID_PPV_ARGS(&ctx->commandLists[i])))) {
            err = "createCommandEncoder: CreateCommandList failed"; return nullptr;
        }
        // 538 归因：调试层消息里标识命令列表（含 ctx 指针，可回查 dll-diag.log）。
        setDebugNameUtf8(ctx->commandLists[i].Get(), "dx12-cmdlist ctx=%p ring=%d",
            (void*)ctx.get(), i);
        // 初始 closed 状态；beginCommandList 时 Reset。
        ctx->commandLists[i]->Close();
    }
    ctx->currentListSlot = 0;
    ctx->commandList = ctx->commandLists[0].Get();
    if (FAILED(gCtx.device->CreateFence(0, D3D12_FENCE_FLAG_NONE, IID_PPV_ARGS(&ctx->fence)))) {
        err = "createCommandEncoder: CreateFence failed"; return nullptr;
    }
    ctx->fenceEvent = CreateEventW(nullptr, FALSE, FALSE, nullptr);
    if (!ctx->fenceEvent) { err = "createCommandEncoder: CreateEvent failed"; return nullptr; }
    dbgLogInfo("createCommandEncoder: done ctx=%p", (void*)ctx.get());
    return ctx.release();
}

void destroyCommandEncoder(CommandContext* ctx) {
    if (!ctx) return;
    DBG_LOG_DEBUG("destroyCommandEncoder: enter fenceValue=%llu", (unsigned long long)ctx->fenceValue);
    // S5：先归还未提交列表可能仍持有的重排暂存块（下面递减 gOpenListCount 后
    // 的 flush 会把哨兵门槛回填成真实 fence 值再释放）。
    releasePackedCopyScratch(ctx);
    // 该 ctx 可能仍有未执行的已提交命令（如 createBuffer(data) 的 submit 后
    // 立即 close）；先等它全部完成再销毁 allocator，否则 GPU 在使用已释放的
    // allocator 会导致 DXGI_ERROR_DEVICE_REMOVED。
    if (ctx->fenceValue > 0) {
        std::string err;
        if (!waitForFenceValue(ctx, ctx->fenceValue, 5000000000ULL, err)) {
            dbgLog("destroyCommandEncoder: wait FAILED: %s", err.c_str());
        }
    }
    // 若该 ctx 仍处于打开（begin 后从未 submit）状态：命令列表即将销毁，
    // 从未进入 GPU 执行队列，引用它的资源随之不再被任何命令列表引用，
    // 因此计入的打开计数一并释放；计数归零时顺带 flush 延迟删除对象。
    if (ctx->listOpen) {
        ctx->listOpen = 0;
        if (gOpenListCount > 0) --gOpenListCount;
        dbgLog("destroyCommandEncoder: openList now=%d", gOpenListCount);
        if (gOpenListCount == 0) flushPendingDeletes();
    }
    if (ctx->fenceEvent) CloseHandle(ctx->fenceEvent);
    delete ctx;
    dbgLogInfo("destroyCommandEncoder: done ctx=%p", (void*)ctx);
}

bool beginCommandList(CommandContext* ctx, std::string& err) {
    if (!ctx) { err = "beginCommandList: null ctx"; return false; }
    // P33 fix：若列表已打开（构造函数或先前调用已打开），幂等返回——不再 Reset
    // 同一 allocator，避免 E_FAIL（allocator 仍在 GPU 使用中）。
    if (ctx->listOpen) return true;
    // P55（command list 三路 ring）：选一个 ring 槽位 = fenceValue % 3。
    // 此前只有单条 commandList，主线程必须等**上一帧**（fenceValue）GPU 执行完
    // 才能 Reset 同一条 list，导致 CPU 录制与 GPU 执行完全串行（实测 GPU 33%/
    // CPU 29% 却只跑到 ~680 FPS）。现在 list 与 allocator 一一对应同一槽位，
    // 录制帧 N 时用的是帧 N-3 的槽位，只需等该槽位**上一次**提交的 per-list
    // fence（slotFence[slot]）完成，即可与最近两帧的 GPU 执行重叠。
    UINT slot = (UINT)(ctx->fenceValue % 3u);
    ctx->currentListSlot = slot;
    ctx->commandList = ctx->commandLists[slot].Get();
    // P55：DX12_CMD_RING=0 回退为旧的串行行为（等最近一次提交的 per-list fence，
    // 即帧 N-1），便于 AB 对比/出问题快速回退。默认开启三路 ring。
    static const bool sCmdRing = [] {
        const char* v = getenv("DX12_CMD_RING");
        return !(v && v[0] == '0');
    }();
    UINT64 waitVal = sCmdRing ? ctx->slotFence[slot] : ctx->fenceValue;
    return beginCommandListWithWait(ctx, waitVal, err);
}

bool beginCommandListWithWait(CommandContext* ctx, UINT64 waitForValue, std::string& err) {
    if (!ctx) { err = "beginCommandListWithWait: null ctx"; return false; }
    // P6 诊断：每帧清空调试层 InfoQueue。消息已由同步回调去重写入独立验证
    // 文件（回调注册失败时这里退回轮询），清空只为限制调试层自身的消息缓存。
    dumpInfoQueueMessages();
    DBG_LOG_DEBUG("beginCommandListWithWait: fenceValue=%llu waitValue=%llu",
        (unsigned long long)ctx->fenceValue, (unsigned long long)waitForValue);
    // P33 async：若 waitForValue > 0，先等 GPU 完成对应提交后再 Reset allocator。
    // 这是对齐官方 Vulkan 双缓冲模式的关键——Vulkan 在 signalSemaphore(idx) 后
    // awaitSubmitCompletion(idx-2) 再 reset command pool，保证 GPU 不再引用。
    // D3D12 等效：Signal(fence, N) → beginCommandList 等 fence=N 完成。
    //
    // P40 fix：改用 per-command-list fence（ctx->fence）而非 queue fence。
    // queue fence 仅表示命令已入队执行，GPU 可能仍在处理；
    // per-command-list fence 在 GPU 真正执行完该命令列表后才 signal，
    // 保证 allocator 不再被 GPU 引用，Reset 不会 hang。
    if (waitForValue > 0) {
        UINT64 cv = 0ULL;
        if (gCtx.queueFence) cv = gCtx.queueFence->GetCompletedValue();
        dbgLogDebug("beginCommandListWithWait: checking qf=%llu cv=%llu qfVal=%llu",
            (unsigned long long)waitForValue, cv,
            (unsigned long long)gCtx.queueFenceValue);
        if (!waitForQueueFenceValue(waitForValue, 5'000'000'000ULL, err)) {
            dbgLog("beginCommandListWithWait: wait FAILED: %s", err.c_str());
            return false;
        }
        dbgLogDebug("beginCommandListWithWait: wait done");
    }
    // P40：等待 per-command-list fence 完成，确保 GPU 已实际执行完引用该
    // allocator 的所有命令，再 Reset——避免 allocator->Reset() 内部 hang。
    if (waitForValue > 0) {
        std::string fenceErr;
        if (!waitForFenceValue(ctx, waitForValue, 5'000'000'000ULL, fenceErr)) {
            dbgLog("beginCommandListWithWait: per-list fence wait FAILED: %s", fenceErr.c_str());
            return false;
        }
        dbgLogDebug("beginCommandListWithWait: per-list fence wait done val=%llu",
            (unsigned long long)waitForValue);
    }
    dbgLogDebug("beginCommandListWithWait: begin allocator reset");
    HRESULT hr = ctx->currentAllocator()->Reset();
    if (FAILED(hr)) { err = "beginCommandListWithWait: allocator Reset " + hrText(hr); return false; }
    dbgLogDebug("beginCommandListWithWait: allocator reset ok");
    dbgLogDebug("beginCommandListWithWait: begin list reset");
    hr = ctx->commandList->Reset(ctx->currentAllocator().Get(), nullptr);
    if (FAILED(hr)) { err = "beginCommandListWithWait: list Reset " + hrText(hr); return false; }
    dbgLogDebug("beginCommandListWithWait: list reset ok");
    dbgLogDebug("beginCommandListWithWait: pre-increment ctx=%p", (void*)ctx);
    ctx->listOpen = 1;
    ctx->inRenderPass = 0;
    ctx->colorTargetsWritten = false;  // 新 command list 从零开始追踪绘制状态
    ++gOpenListCount;  // 延迟销毁：登记打开计数，submit 完成前不释放资源
    dbgLogDebug("beginCommandListWithWait: post-increment openList=%d ctx=%p", gOpenListCount, (void*)ctx);
    // submit 阻塞等待 GPU 完成（见 submitCommandList），此处清空 resourceState
    // 后一切资源视为初始态是正确且保守的（D3D12 驱动会按实际 GPU 状态纠正）。
    ctx->resourceState.clear();
    // S5 防御：若上一条列表没有走 endCommandList（异常路径），这里把残留的
    // 重排暂存块交还延迟销毁。正常路径在 endCommandList 已清空（此时为空操作）。
    releasePackedCopyScratch(ctx);
    // P20 fix：使用 4 个半区（ring x4）确保三帧飞行时安全交替。
    // fenceValue % 4 保证帧 N+2 写入的半区 ≠ 帧 N/N+1 GPU 正在读的半区。
    ctx->drawHeapSlotBase = (UINT)(ctx->fenceValue % kDrawHeapSections) * kDrawHeapPerFrame;
    ctx->nextDrawSlot = 0;
    // RTV/DSV 是 CPU-only 描述符堆：命令列表提交时驱动已捕获描述符内容，
    // 双 allocator + value-2 完成等待保证旧命令已结束，可每帧从 0 复用。
    // P24：仅帧级瞬态堆（frameRtvHeap/dsvHeap）每帧清零；rtvHeap 上的
    // backbuffer RTV 由 allocRtvHandle 持久分配，绝不能覆盖（曾致 blit 把
    // 颜色纹理当 RT 绑定 → 黑屏）。
    // ERROR 538 fix: the frame descriptor counters are PER-CONTEXT now (see
    // CommandContext::nextFrameRtv/nextDsv); resetting the old shared globals
    // here left each context's own counter growing until the RTV/DSV heap
    // exhausted (observed: rameDsvFor: dsv heap exhausted after ~9 s in
    // world; the 20:52:34 "interrupted" sweep crash was this same failure).
    ctx->nextFrameRtv = 0;
    ctx->nextDsv = 0;
    // P64：帧级 RTV/DSV 句柄随堆槽位清零而失效；setPipeline 快速路径同理（新 list 无
    // 已绑定的 PSO/根签名）。必须与本 list 的生命周期严格一致。
    ctx->rtvCache.clear();
    ctx->dsvCache.clear();
    ctx->cachedPso = nullptr;
    ID3D12DescriptorHeap* drawHeaps[] = { gCtx.drawHeap.Get() };
    ctx->commandList->SetDescriptorHeaps(1, drawHeaps);
    if (passFlowEnabled()) {
        diagLogLine("dx12-flow: list-begin ctx=%p fence=%llu slot=%d", (void*)ctx,
            (unsigned long long)ctx->fenceValue, (int)ctx->currentListSlot);
    }
    return true;
}

bool endCommandList(CommandContext* ctx, std::string& err) {
    if (!ctx) { err = "endCommandList: null ctx"; return false; }
    if (!ctx->listOpen) return true;  // 幂等
    // 采样纹理在本 list 内被 transition 到 SHADER_RESOURCE 后，命令列表结束时
    // 必须回切 COMMON，保持"列表结束一切资源回 COMMON"的约定。否则下一
    // command list 在 beginCommandList 清空 resourceState 后按 COMMON 写 Before
    // 状态，与 GPU 上遗留的 SHADER_RESOURCE 错配 → 每帧验证 ERROR
    // （"Before state ... does not match ... preceding ResourceBarrier"）。
    for (auto it = ctx->resourceState.begin(); it != ctx->resourceState.end(); ) {
        if (it->second & (D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
                         | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE)) {
            if (it->second != D3D12_RESOURCE_STATE_COMMON)
                resourceBarrier(ctx->commandList, it->first, it->second,
                    D3D12_RESOURCE_STATE_COMMON);
            it = ctx->resourceState.erase(it);
        } else {
            ++it;
        }
    }
    // copy 操作（copyBufferToBuffer / copyBufferToTexture 等）会把 DEFAULT 堆的
    // 源/目的 buffer 留在 COPY_SOURCE / COPY_DEST；若不清理，下一帧 beginCommandList
    // 清空 resourceState 后按 INITIAL 写 Before，GPU 实际仍在 COPY_SOURCE/COPY_DEST
    // → 验证 ERROR。统一回切 COMMON。
    // S3 之后 UPLOAD/READBACK 堆资源不会再进入 resourceState（不允许过渡，见
    // transitionBufferTo），因此这里不再需要 "staging buffer → GENERIC_READ" 的特例：
    // 那份特例的存在意义只是撤销一条本来就不该发出的 UPLOAD barrier。
    for (auto it = ctx->resourceState.begin(); it != ctx->resourceState.end(); ) {
        if (it->second == D3D12_RESOURCE_STATE_COMMON) {
            it = ctx->resourceState.erase(it);
        } else {
            resourceBarrier(ctx->commandList, it->first, it->second,
                D3D12_RESOURCE_STATE_COMMON);
            it = ctx->resourceState.erase(it);
        }
    }
    // S5：紧凑纹理上传用过的重排暂存块随本列表一起归还（fence 门控延迟销毁）。
    // 必须在 Close/提交之前登记：它们被本列表引用，释放门槛按"本次提交后的 fence"算。
    releasePackedCopyScratch(ctx);
    HRESULT hr = ctx->commandList->Close();
    if (FAILED(hr)) {
        // P6 诊断：Close 返回 E_INVALIDARG 通常是 debug layer 的验证错误
        // （UPLOAD heap 非法 transition、未绑定/越界描述符、root 参数未设置、
        // PSO 与 root signature 不匹配等）。附加 InfoQueue 最近消息定位具体
        // 非法调用——这是 Close 失败时唯一的确定性证据。
        err = "endCommandList: Close " + hrText(hr) + " — " + deviceStatusText();
        return false;
    }
    ctx->listOpen = 0;
    // P44 fix：gOpenListCount 必须与 listOpen 严格一一对应。
    // 此前 endCommandList 只置 listOpen=0 而不递减计数，导致一次性
    // （device==null）encoder 的 close() 路径（先 end 后 destroy）永远
    // 泄漏计数：destroy 时 listOpen 已为 0，不再递减 → 计数单调上涨 →
    // flushPendingDeletes 饥饿 → 加载末期一次性释放大批对象时崩溃。
    // 现在统一由“listOpen 1→0”的唯一收口点递减；submit / destroy / 渲染
    // 线程 abort 路径不再重复递减。注意此处**不**触发 flush——延迟删除
    // 必须等到渲染线程 present fence 之后（见 renderThread post-present）。
    if (gOpenListCount > 0) --gOpenListCount;
    dbgLogDebug("endCommandList: openList now=%d ctx=%p", gOpenListCount, (void*)ctx);
    return true;
}

UINT64 submitCommandList(CommandContext* ctx, std::string& err) {
    if (!ctx) { err = "submitCommandList: null ctx"; return 0; }
    // P33 fix：命令列表未打开说明本帧没有任何录制内容。此时若仍执行
    // ExecuteCommandLists，会把**上一条已提交的命令列表**再执行一遍
    // （D3D12 中重复执行同一条 list 是合法的，但会重复写入同一批资源）。
    // 这里按“空帧”处理：不执行，但仍返回当前 queue fence 让调用方继续 present。
    if (!ctx->listOpen) {
        dbgLog("submitCommandList: no open list — skip execute (empty frame) ctx=%p", (void*)ctx);
        return gCtx.queueFenceValue > 0 ? gCtx.queueFenceValue : 1;
    }
    if (!endCommandList(ctx, err)) return 0;
    UINT64 value = ctx->fenceValue + 1;
    // P15 诊断：每 30 帧打印 submit 摘要（含 fence 值 + queueFence）
    if ((value % 30ULL) == 1) {
        dbgLogInfo("submitCommandList: frame=%llu ctx=%p queueFence=%llu",
            (unsigned long long)value, (void*)ctx,
            (unsigned long long)gCtx.queueFenceValue);
    }
    DBG_LOG_DEBUG("submit: ExecuteCommandLists enter (v->%llu)", (unsigned long long)value);
    ID3D12CommandList* lists[] = { ctx->commandList };
    gCtx.queue->ExecuteCommandLists(1, lists);
    value = ++ctx->fenceValue;
    // P55：记录本槽位（currentListSlot）最后一次提交的 per-list fence，供 3 帧后
    // 的 beginCommandList 等待该槽位 GPU 执行完成后再 Reset 其 list/allocator。
    ctx->slotFence[ctx->currentListSlot] = value;
    DBG_LOG_DEBUG("submit: executed, Signal v=%llu", (unsigned long long)value);
    if (FAILED(gCtx.queue->Signal(ctx->fence.Get(), value))) {
        err = "submitCommandList: Signal failed"; return 0;
    }
    // 全局队列 fence 同步推进：createFence token 的完成条件 = 下一次提交。
    // 官方语义（共享 encoder 的 submit index）下，fence 在任意 ctx 的下一次
    // ExecuteCommandLists 后完成；这里用设备级计数器复现。
    {
        UINT64 qv = ++gCtx.queueFenceValue;
        if (FAILED(gCtx.queue->Signal(gCtx.queueFence.Get(), qv))) {
            err = "submitCommandList: Signal(queue) failed"; return 0;
        }
        // P33 async：记录本次 submit 的 queue fence 值，供 beginCommandListWithWait
        // 等待。下一帧 begin 时传入此值，确保 GPU 完成当前帧后才 Reset allocator。
        ctx->lastSubmitQueueFence = qv;
        // P40：记录 per-command-list fence 值，确保 GPU 实际执行完引用该
        // allocator 的所有命令后再 Reset——这是避免 hang 的关键同步点。
        ctx->prevFenceValue = value;
        dbgLogDebug("renderThread: submitCommandList done ctx=%p value=%llu qf=%llu lastQF=%llu",
            (void*)ctx, (unsigned long long)value, (unsigned long long)gCtx.queueFenceValue,
            (unsigned long long)ctx->lastSubmitQueueFence);
    }
    // P18：记录 per-backbuffer fence 值，供 acquireSurface 按需同步（非阻塞）。
    // submit 本身不等待 GPU，改为在 acquireSurface 中检查重用的 back buffer
    // 是否仍被 GPU 使用（上次 blit 未完成时等待），避免渲染线程阻塞导致鼠标卡顿。
    Dx12Surface* s = getActiveSurface();
    if (s) {
        int idx = s->currentImageIndex;
        if (idx >= 0 && idx < (int)kSurfaceBufferCount) {
            if (s->surfaceFences.size() < (size_t)kSurfaceBufferCount)
                s->surfaceFences.resize(kSurfaceBufferCount, 0);
            s->surfaceFences[(size_t)idx] = gCtx.queueFenceValue;
        }
    }
    DBG_LOG_DEBUG("submit: done v=%llu qf=%llu", (unsigned long long)value,
        (unsigned long long)gCtx.queueFenceValue);
    // 提交并同步等待完成：本命令列表已执行完，其引用的资源可安全释放。
    // 注意：flushPendingDeletes() 不在 submit 时调用，而是延迟到渲染线程
    // presentSurface + present fence signal 之后执行，确保 GPU 工作（含 display
    // controller flip）完成后才释放延迟删除对象。
    // P44 fix：openList 的递减已统一由 endCommandList（listOpen 1→0 的唯一
    // 收口点）完成，此处不再重复递减（否则会双重递减导致计数提前归零）。
    return gCtx.queueFenceValue;
}

bool waitForFenceValue(CommandContext* ctx, UINT64 value, UINT64 timeoutNs,
    std::string& err) {
    if (!ctx) { err = "waitForFenceValue: null ctx"; return false; }
    UINT64 cv = ctx->fence->GetCompletedValue();
    DBG_LOG_DEBUG("waitFence: value=%llu completed=%llu", (unsigned long long)value, (unsigned long long)cv);
    if (cv >= value) return true;
    HRESULT hr = ctx->fence->SetEventOnCompletion(value, ctx->fenceEvent);
    if (FAILED(hr)) { err = "waitForFenceValue: SetEventOnCompletion " + hrText(hr); return false; }
    DWORD ms = (DWORD)((timeoutNs + 999999ULL) / 1000000ULL);
    if (WaitForSingleObject(ctx->fenceEvent, ms) != WAIT_OBJECT_0) {
        err = "waitForFenceValue: timed out after " + std::to_string(timeoutNs) + "ns";
        dbgLog("waitFence: TIMEOUT value=%llu completed=%llu",
            (unsigned long long)value,
            (unsigned long long)ctx->fence->GetCompletedValue());
        return false;
    }
    dbgLogDebug("waitFence: OK value=%llu", (unsigned long long)value);
    return true;
}

UINT64 currentFenceValue(CommandContext* ctx) {
    return ctx ? ctx->fenceValue : 0;
}

// 全局队列 fence 等待（createFence token 的 awaitCompletion）：等待对象是
// 设备级 queueFence，目标值 = 创建时 queueFenceValue+1，下一次任意 ctx 的
// 提交后完成（官方"共享 encoder 的 submit index"语义）。
// P60：改为每线程复用一个 auto-reset 事件（原实现每次调用 CreateEventW +
// CloseHandle；该路径由 StagedVertexBuffer 每帧大量轮询触发，是 dx12WaitForFence
// 热度来源）。因同一事件上可能残留更早（更低 fence 值）的 SetEventOnCompletion
// 注册，等待返回后必须回读 GetCompletedValue 复核，避免把"更早的值到达"误判为
// 本次目标已完成（否则会提前回收在飞 buffer）。auto-reset 事件在每次
// WaitForSingleObject 消费后自动复位，故复核失败可安全重试。
bool waitForQueueFenceValue(UINT64 value, UINT64 timeoutNs, std::string& err) {
    if (!gCtx.queueFence) {
        err = "waitForQueueFenceValue: queue fence not initialized";
        return false;
    }
    UINT64 cv = gCtx.queueFence->GetCompletedValue();
    dbgLogDebug("waitQFence: value=%llu completed=%llu", (unsigned long long)value,
        (unsigned long long)cv);
    if (cv >= value) return true;
    // P60 快路径：零超时 = 纯轮询（官方 GpuFence.awaitCompletion(0) 语义，官方
    // StagedVertexBuffer 回收 buffer 依赖它）。已确认未完成，直接返回 false，
    // 不创建事件对象——原路径每次都会 CreateEventW/SetEventOnCompletion/
    // WaitForSingleObject(0)/CloseHandle。
    if (timeoutNs == 0) {
        err = "waitForQueueFenceValue: timed out after 0ns";
        return false;
    }
    static thread_local HANDLE t_queueFenceEvent = nullptr;
    if (!t_queueFenceEvent) {
        t_queueFenceEvent = CreateEventW(nullptr, FALSE, FALSE, nullptr);
        if (!t_queueFenceEvent) {
            err = "waitForQueueFenceValue: CreateEvent failed";
            return false;
        }
    }
    // 上限钳制：Java awaitCompletion(Long.MAX_VALUE) 换算后的纳秒数溢出 DWORD，
    // 直接 cast 会得到很小的毫秒数（把"永久等待"变成瞬时轮询）。钳到 ~49.7 天。
    UINT64 ms64 = (timeoutNs + 999999ULL) / 1000000ULL;
    DWORD ms = ms64 > 0xFFFFFFF0ULL ? 0xFFFFFFF0ULL : (DWORD)ms64;
    for (;;) {
        HRESULT hr = gCtx.queueFence->SetEventOnCompletion(value, t_queueFenceEvent);
        if (FAILED(hr)) {
            err = "waitForQueueFenceValue: SetEventOnCompletion " + hrText(hr);
            return false;
        }
        DWORD wr = WaitForSingleObject(t_queueFenceEvent, ms);
        // 回读复核：事件可能被同一事件上更早的注册误触发。
        if (gCtx.queueFence->GetCompletedValue() >= value) {
            DBG_LOG_DEBUG("waitQFence: OK value=%llu", (unsigned long long)value);
            return true;
        }
        if (wr != WAIT_OBJECT_0) {
            err = "waitForQueueFenceValue: timed out after " + std::to_string(timeoutNs) + "ns";
            dbgLog("waitQFence: TIMEOUT value=%llu completed=%llu",
                (unsigned long long)value,
                (unsigned long long)gCtx.queueFence->GetCompletedValue());
            return false;
        }
        // 被更早注册误触发：继续等待本次目标值。
    }
}

UINT64 currentQueueFenceValue() {
    return gCtx.queueFenceValue;
}

// 读回单个 timestamp 的通用实现：录制 EndQuery + ResolveQueryData 到 READBACK
// buffer，提交并等待，然后 map 读。list 在调用前必须已 Close。
bool resolveQuery(QueryPool* pool, int start, int count, long long* out,
    std::string& err) {
    if (!pool) { err = "resolveQuery: null pool"; return false; }
    if (start < 0 || count <= 0 || start + count > pool->size) {
        err = "resolveQuery: invalid range"; return false;
    }
    ComPtr<ID3D12CommandAllocator> alloc;
    ComPtr<ID3D12GraphicsCommandList> list;
    if (FAILED(gCtx.device->CreateCommandAllocator(
            D3D12_COMMAND_LIST_TYPE_DIRECT, IID_PPV_ARGS(&alloc))) ||
        FAILED(gCtx.device->CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT,
            alloc.Get(), nullptr, IID_PPV_ARGS(&list)))) {
        err = "resolveQuery: create command list failed"; return false;
    }
    D3D12_HEAP_PROPERTIES heap{};
    heap.Type = D3D12_HEAP_TYPE_READBACK;
    D3D12_RESOURCE_DESC desc{};
    desc.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER;
    desc.Width = (UINT64)count * sizeof(long long);
    desc.Height = 1;
    desc.DepthOrArraySize = 1;
    desc.MipLevels = 1;
    desc.SampleDesc.Count = 1;
    desc.Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR;
    ComPtr<ID3D12Resource> readback;
    if (FAILED(gCtx.device->CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE,
            &desc, D3D12_RESOURCE_STATE_COPY_DEST, nullptr, IID_PPV_ARGS(&readback)))) {
        err = "resolveQuery: readback alloc failed"; return false;
    }
    list->ResolveQueryData(pool->heap.Get(), D3D12_QUERY_TYPE_TIMESTAMP,
        (UINT)start, (UINT)count, readback.Get(), 0);
    list->Close();
    if (!flushAndWait(list.Get(), err)) return false;
    void* p = nullptr;
    readback->Map(0, nullptr, &p);
    memcpy(out, p, (size_t)count * sizeof(long long));
    readback->Unmap(0, nullptr);
    return true;
}

long long getTimestampNow(CommandContext* ctx, std::string& err) {
    (void)ctx;
    if (!ensureDevice(err)) return 0;
    QueryPool* pool = createQueryPool(1, err);
    if (!pool) return 0;
    ComPtr<ID3D12CommandAllocator> alloc;
    ComPtr<ID3D12GraphicsCommandList> list;
    if (FAILED(gCtx.device->CreateCommandAllocator(
            D3D12_COMMAND_LIST_TYPE_DIRECT, IID_PPV_ARGS(&alloc))) ||
        FAILED(gCtx.device->CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT,
            alloc.Get(), nullptr, IID_PPV_ARGS(&list)))) {
        destroyQueryPool(pool); err = "getTimestampNow: create command list failed"; return 0;
    }
    D3D12_HEAP_PROPERTIES heap{};
    heap.Type = D3D12_HEAP_TYPE_READBACK;
    D3D12_RESOURCE_DESC desc{};
    desc.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER;
    desc.Width = sizeof(long long);
    desc.Height = 1;
    desc.DepthOrArraySize = 1;
    desc.MipLevels = 1;
    desc.SampleDesc.Count = 1;
    desc.Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR;
    ComPtr<ID3D12Resource> readback;
    if (FAILED(gCtx.device->CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE,
            &desc, D3D12_RESOURCE_STATE_COPY_DEST, nullptr, IID_PPV_ARGS(&readback)))) {
        destroyQueryPool(pool); err = "getTimestampNow: readback alloc failed"; return 0;
    }
    list->EndQuery(pool->heap.Get(), D3D12_QUERY_TYPE_TIMESTAMP, 0);
    list->ResolveQueryData(pool->heap.Get(), D3D12_QUERY_TYPE_TIMESTAMP, 0, 1,
        readback.Get(), 0);
    list->Close();
    if (!flushAndWait(list.Get(), err)) { destroyQueryPool(pool); return 0; }
    long long ts = 0;
    void* p = nullptr;
    readback->Map(0, nullptr, &p);
    memcpy(&ts, p, sizeof(ts));
    readback->Unmap(0, nullptr);
    destroyQueryPool(pool);
    return ts;
}

// ---------------------------------------------------------------------------
// 命令录制（P3）：copy / clear / render pass / timestamp
// ---------------------------------------------------------------------------

bool copyBufferToBuffer(CommandContext* ctx, Dx12Object* src, long long srcOffset,
    Dx12Object* dst, long long dstOffset, long long size, std::string& err) {
    if (!ctx || !ctx->listOpen) { err = "copyBufferToBuffer: no open command list"; return false; }
    if (!src || !dst || src->kind != Dx12Object::Kind::Buffer ||
        dst->kind != Dx12Object::Kind::Buffer) {
        err = "copyBufferToBuffer: invalid buffer handle"; return false;
    }
    if (srcOffset < 0 || dstOffset < 0 || size < 0 ||
        srcOffset + size > src->size || dstOffset + size > dst->size) {
        err = "copyBufferToBuffer: range out of bounds"; return false;
    }
    // P56：移除 P6/P23 遗留的两段 UPLOAD 源诊断（每次拷贝都 Map + 扫描/格式化 + Unmap）。
    // 它们不受日志级别保护、在 Release 中依然无条件执行，而顶点/UBO 上传正是每帧高频
    // 路径（StagedVertexBuffer / GlobalSettingsUniform / UberGpuBuffer），曾把 dx12CopyBuffer
    // 抬到 P53 热点约 12%。语义不变：CopyBufferRegion 本就不改写源数据。
    transitionBufferTo(ctx, src, D3D12_RESOURCE_STATE_COPY_SOURCE);
    transitionBufferTo(ctx, dst, D3D12_RESOURCE_STATE_COPY_DEST);
    ctx->commandList->CopyBufferRegion(dst->resource.Get(), (UINT64)dstOffset,
        src->resource.Get(), (UINT64)srcOffset, (UINT64)size);
    // DEFAULT（显存）缓冲不能在拷贝后停在 COPY_DEST：体素顶点/索引缓冲搬到
    // DEFAULT 堆后，下一帧 IASetVertexBuffers/Draw 会以 COPY_DEST 状态读取，
    // 表现为黑屏/丢面。UPLOAD 源不需要额外处理，这里只回切 DEFAULT 目标。
    if (dst->heapType == D3D12_HEAP_TYPE_DEFAULT) {
        transitionBufferTo(ctx, dst, D3D12_RESOURCE_STATE_GENERIC_READ);
    }
    return true;
}

// 构建绑定到指定 mip slice 的 RTV 描述符。原实现用 nullptr desc → 恒绑 mip0，
// 官方 TextureAtlas 图集上传对每个 mipViews[level] 发起 render pass（逐级写入
// mip1..N），mip0 以外的层级从未被写入 → 远处/大 LOD 采样到未初始化内容
// （黑色远区块 / 个别方块呈 4px 粗颗粒模糊）。2D array / cubemap 保持整 array
// 语义（与 nullptr desc 一致），仅修正 mip slice。
static D3D12_RENDER_TARGET_VIEW_DESC makeRtvDesc(Dx12Object* tex, int mip) {
    D3D12_RENDER_TARGET_VIEW_DESC d{};
    d.Format = tex->dxgiFormat;
    auto rd = tex->resource->GetDesc();
    int mips = (int)rd.MipLevels;
    UINT mipU = (UINT)std::max(0, std::min(mip, mips - 1));
    if (rd.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D && rd.DepthOrArraySize > 1) {
        d.ViewDimension = D3D12_RTV_DIMENSION_TEXTURE2DARRAY;
        d.Texture2DArray.MipSlice = mipU;
        d.Texture2DArray.FirstArraySlice = 0;
        d.Texture2DArray.ArraySize = rd.DepthOrArraySize;
        d.Texture2DArray.PlaneSlice = 0;
    } else {
        d.ViewDimension = D3D12_RTV_DIMENSION_TEXTURE2D;
        d.Texture2D.MipSlice = mipU;
        d.Texture2D.PlaneSlice = 0;
    }
    return d;
}

// 构建绑定到指定 mip slice 的 DSV 描述符（用途同 makeRtvDesc）。
static D3D12_DEPTH_STENCIL_VIEW_DESC makeDsvDesc(Dx12Object* tex, int mip) {
    D3D12_DEPTH_STENCIL_VIEW_DESC d{};
    d.Format = tex->dxgiFormat;
    auto rd = tex->resource->GetDesc();
    int mips = (int)rd.MipLevels;
    UINT mipU = (UINT)std::max(0, std::min(mip, mips - 1));
    if (rd.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D && rd.DepthOrArraySize > 1) {
        d.ViewDimension = D3D12_DSV_DIMENSION_TEXTURE2DARRAY;
        d.Texture2DArray.MipSlice = mipU;
        d.Texture2DArray.FirstArraySlice = 0;
        d.Texture2DArray.ArraySize = rd.DepthOrArraySize;
    } else {
        d.ViewDimension = D3D12_DSV_DIMENSION_TEXTURE2D;
        d.Texture2D.MipSlice = mipU;
    }
    return d;
}

// P64：取（或创建）(资源, mip) 对应的帧级瞬态 RTV。同一命令列表内复用同一 CPU 句柄，
// 免去重复的 CreateRenderTargetView 驱动调用。句柄有效性由 beginCommandList 中
// 帧级 RTV/DSV 槽位与 cache 在本 list 的 begin 处同点清零（per-context, ERROR 538 fix）。
static bool frameRtvFor(CommandContext* ctx, Dx12Object* tex, int mip,
    D3D12_CPU_DESCRIPTOR_HANDLE& out, std::string& err) {
    RtvDsvKey key{ tex->resource.Get(), (UINT)mip };
    auto it = ctx->rtvCache.find(key);
    if (it != ctx->rtvCache.end()) { out = it->second; return true; }
    // ERROR 538 fix：本 ctx 私有的 RTV 堆（见 dx12_device.h CommandContext 注释）。
    // 共享堆 + 全局槽位计数的旧实现在多 ctx 交错录制时会把别的列表的视图写进
    // 本列表已缓存的槽位，OMSetRenderTargets 于是在执行时绑到错误资源。
    if (!ctx->frameRtvHeapOwn) {
        if (!createHeap(gCtx.device.Get(), D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                CommandContext::kCtxFrameRtvSlots, D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
                ctx->frameRtvHeapOwn)) {
            err = "frameRtvFor: per-ctx RTV heap create failed";
            return false;
        }
        diagLogLine("dx12-device: per-ctx frame RTV heap created ctx=%p slots=%u "
                    "(538 fix: was one shared heap + global slot counter)",
            (void*)ctx, CommandContext::kCtxFrameRtvSlots);
    }
    if (ctx->nextFrameRtv >= CommandContext::kCtxFrameRtvSlots) {
        err = "frameRtvFor: frame rtv heap exhausted";
        return false;
    }
    D3D12_CPU_DESCRIPTOR_HANDLE cpu = ctx->frameRtvHeapOwn->GetCPUDescriptorHandleForHeapStart();
    cpu.ptr += (SIZE_T)ctx->nextFrameRtv * gCtx.rtvInc;
    ++ctx->nextFrameRtv;
    D3D12_RENDER_TARGET_VIEW_DESC desc = makeRtvDesc(tex, mip);
    gCtx.device->CreateRenderTargetView(tex->resource.Get(), &desc, cpu);
    ctx->rtvCache.emplace(key, cpu);
    out = cpu;
    return true;
}

// P64：DSV 版（语义同上，句柄来自本 ctx 的私有 dsvHeapOwn）。
static bool frameDsvFor(CommandContext* ctx, Dx12Object* tex, int mip,
    D3D12_CPU_DESCRIPTOR_HANDLE& out, std::string& err) {
    RtvDsvKey key{ tex->resource.Get(), (UINT)mip };
    auto it = ctx->dsvCache.find(key);
    if (it != ctx->dsvCache.end()) { out = it->second; return true; }
    if (!ctx->dsvHeapOwn) {
        if (!createHeap(gCtx.device.Get(), D3D12_DESCRIPTOR_HEAP_TYPE_DSV,
                CommandContext::kCtxFrameDsvSlots, D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
                ctx->dsvHeapOwn)) {
            err = "frameDsvFor: per-ctx DSV heap create failed";
            return false;
        }
        diagLogLine("dx12-device: per-ctx frame DSV heap created ctx=%p slots=%u "
                    "(538 fix: was one shared heap + global slot counter)",
            (void*)ctx, CommandContext::kCtxFrameDsvSlots);
    }
    if (ctx->nextDsv >= CommandContext::kCtxFrameDsvSlots) {
        err = "frameDsvFor: dsv heap exhausted";
        return false;
    }
    D3D12_CPU_DESCRIPTOR_HANDLE cpu = ctx->dsvHeapOwn->GetCPUDescriptorHandleForHeapStart();
    cpu.ptr += (SIZE_T)ctx->nextDsv * gCtx.dsvInc;
    ++ctx->nextDsv;
    D3D12_DEPTH_STENCIL_VIEW_DESC desc = makeDsvDesc(tex, mip);
    gCtx.device->CreateDepthStencilView(tex->resource.Get(), &desc, cpu);
    ctx->dsvCache.emplace(key, cpu);
    out = cpu;
    return true;
}

bool clearColorTexture(CommandContext* ctx, Dx12Object* tex,
    float r, float g, float b, float a, std::string& err) {
    if (!ctx || !ctx->listOpen) { err = "clearColorTexture: no open command list"; return false; }
    if (!tex || tex->kind != Dx12Object::Kind::Texture) {
        err = "clearColorTexture: invalid texture"; return false;
    }
    if (!(tex->usage & 8)) {  // RENDER_ATTACHMENT
        err = "clearColorTexture: texture lacks RENDER_ATTACHMENT"; return false;
    }
    // P24：帧级瞬态 RTV（frameRtvHeap），每帧从 0 复用，不与 backbuffer RTV 冲突。
    // P64：同一命令列表内 (资源, mip=0) 的 RTV 走缓存，只创建一次。
    D3D12_CPU_DESCRIPTOR_HANDLE cpu{};
    if (!frameRtvFor(ctx, tex, 0, cpu, err)) return false;
    transitionTextureTo(ctx, tex, D3D12_RESOURCE_STATE_RENDER_TARGET);
    const float color[4] = { r, g, b, a };
    ctx->commandList->ClearRenderTargetView(cpu, color, 0, nullptr);
    // P64：不再回切 COMMON。若随后 beginRenderPass 以同一纹理为附件，可省去
    // COMMON→RENDER_TARGET 的重复 barrier；否则由 endCommandList 的收尾循环统一
    // 回切（该循环已覆盖 RENDER_TARGET/DEPTH_WRITE 等非提升状态）。
    return true;
}

bool clearDepthTexture(CommandContext* ctx, Dx12Object* tex, double depth,
    std::string& err) {
    if (!ctx || !ctx->listOpen) { err = "clearDepthTexture: no open command list"; return false; }
    if (!tex || tex->kind != Dx12Object::Kind::Texture) {
        err = "clearDepthTexture: invalid texture"; return false;
    }
    D3D12_CPU_DESCRIPTOR_HANDLE cpu{};
    if (!frameDsvFor(ctx, tex, 0, cpu, err)) return false;
    transitionTextureTo(ctx, tex, D3D12_RESOURCE_STATE_DEPTH_WRITE);
    ctx->commandList->ClearDepthStencilView(cpu,
        D3D12_CLEAR_FLAG_DEPTH | D3D12_CLEAR_FLAG_STENCIL, (FLOAT)depth, 0, 0, nullptr);
    // P64：不再回切 COMMON（同 clearColorTexture：后续 beginRenderPass 复用 DEPTH_WRITE，
    // 彻底未用的由 endCommandList 收尾回切）。
    return true;
}

bool clearColorTextureRegion(CommandContext* ctx, Dx12Object* tex,
    float r, float g, float b, float a, int x, int y, int w, int h,
    std::string& err) {
    if (!ctx || !ctx->listOpen) { err = "clearColorTextureRegion: no open command list"; return false; }
    if (!tex || tex->kind != Dx12Object::Kind::Texture) {
        err = "clearColorTextureRegion: invalid texture"; return false;
    }
    if (!(tex->usage & 8)) {  // RENDER_ATTACHMENT
        err = "clearColorTextureRegion: texture lacks RENDER_ATTACHMENT"; return false;
    }
    if (w <= 0 || h <= 0) return true;  // 空区域：无事可做
    D3D12_CPU_DESCRIPTOR_HANDLE cpu{};
    if (!frameRtvFor(ctx, tex, 0, cpu, err)) return false;
    transitionTextureTo(ctx, tex, D3D12_RESOURCE_STATE_RENDER_TARGET);
    const float color[4] = { r, g, b, a };
    D3D12_RECT rc{ x, y, x + w, y + h };
    ctx->commandList->ClearRenderTargetView(cpu, color, 1, &rc);
    // P64：不回切 COMMON（与 clearColorTexture 一致，交由 endCommandList 收尾）。
    return true;
}

bool clearDepthTextureRegion(CommandContext* ctx, Dx12Object* tex, double depth,
    int x, int y, int w, int h, std::string& err) {
    if (!ctx || !ctx->listOpen) { err = "clearDepthTextureRegion: no open command list"; return false; }
    if (!tex || tex->kind != Dx12Object::Kind::Texture) {
        err = "clearDepthTextureRegion: invalid texture"; return false;
    }
    if (w <= 0 || h <= 0) return true;  // 空区域：无事可做
    D3D12_CPU_DESCRIPTOR_HANDLE cpu{};
    if (!frameDsvFor(ctx, tex, 0, cpu, err)) return false;
    transitionTextureTo(ctx, tex, D3D12_RESOURCE_STATE_DEPTH_WRITE);
    D3D12_RECT rc{ x, y, x + w, y + h };
    ctx->commandList->ClearDepthStencilView(cpu,
        D3D12_CLEAR_FLAG_DEPTH | D3D12_CLEAR_FLAG_STENCIL, (FLOAT)depth, 0, 1, &rc);
    // P64：不回切 COMMON（与 clearDepthTexture 一致，交由 endCommandList 收尾）。
    return true;
}

// ---------------------------------------------------------------------------
// S5 fix：紧凑源数据 → **一次**完全合法的 CopyTextureRegion。
//
// D3D12 对 D3D12_PLACED_SUBRESOURCE_FOOTPRINT 有两条硬性要求：
//   * Footprint.RowPitch 必须是 D3D12_TEXTURE_DATA_PITCH_ALIGNMENT（256）的倍数；
//   * PlacedFootprint.Offset 必须是 D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT（512）的倍数。
//
// 客户端（Minecraft / 我们的 staging 块）给的是**紧凑**数据：行距 = 一行真实字节数，
// 起点 = 块内偏移。两者通常都不满足上面的对齐要求，所以不能把紧凑行直接当成
// footprint 下发。修复前的做法是逐行发 CopyTextureRegion、RowPitch=紧凑行距、
// Offset=行起点——注释自认"可能未 256 对齐，部分驱动允许"。那是未定义行为：
// 当前驱动因为 Height==1 忽略 RowPitch 才碰巧正确。
//
// 现在改为：CPU 侧把 rows 行重排进命令列表的"重排暂存区"（行距 = align256(rowBytes)，
// 偏移按 512 对齐 bump 分配，见 reservePackedCopyScratch），然后只发一次合法拷贝。
// 暂存块由本列表持有，endCommandList 时整批走 destroyObject 的 fence 门控延迟释放
// （GPU 在飞时绝不 delete），之后命中的是 P60 的 buffer 复用池。
//
// 返回 false 仅表示参数/分配错误；调用方负责错误传播。
// ---------------------------------------------------------------------------
static bool uploadCompactRowsToTexture(CommandContext* ctx, Dx12Object* srcBuf,
    UINT64 srcOffset, UINT srcRowBytes, UINT rowBytes, Dx12Object* dstTex,
    UINT subresource, int dstX, int dstY, UINT dstZ, int w, int h, std::string& err) {

    const DXGI_FORMAT fmt = dstTex->dxgiFormat;
    const UINT pitch = (UINT)alignUp64((UINT64)rowBytes,
        (UINT64)D3D12_TEXTURE_DATA_PITCH_ALIGNMENT);
    // 紧凑布局的真实行数：BC 压缩格式是块行数 ceil(h/4)，否则 = h。
    const UINT rows = rowCountFor(fmt, (UINT)h);
    const UINT64 total = (UINT64)pitch * (UINT64)rows;

    // 源数据必须整段落在源缓冲内。旧逐行实现没有这个检查：h 行 * 紧凑行距
    // 一旦越过缓冲末尾就是 CPU 侧越界读。
    const UINT64 needSrc = srcOffset + (UINT64)(rows - 1) * (UINT64)srcRowBytes
        + (UINT64)rowBytes;
    if (srcBuf->size <= 0 || needSrc > (UINT64)srcBuf->size) {
        err = "copyBufferToTexture: source range out of bounds (need="
            + std::to_string((long long)needSrc) + " size="
            + std::to_string(srcBuf->size) + ")";
        return false;
    }
    // 防御性自检：这两条就是 S5 的全部要求，永不应失败。
    if (rows == 0 || pitch < rowBytes
        || (pitch % D3D12_TEXTURE_DATA_PITCH_ALIGNMENT) != 0) {
        err = "copyBufferToTexture: invalid footprint pitch " + std::to_string(pitch);
        return false;
    }

    // 源不是 CPU 可见的 UPLOAD 堆（理论上不该发生：所有调用点传的都是 staging 块）
    // 时无法重排。保留旧的逐行路径以免让上传直接失败，但那条路径的 Offset 对齐
    // 不合法（S5），因此留一条一次性告警。
    if (srcBuf->heapType != D3D12_HEAP_TYPE_UPLOAD) {
        static bool sWarnedNonUpload = false;
        if (!sWarnedNonUpload) {
            sWarnedNonUpload = true;
            diagLogLine("dx12-device: copyBufferToTexture compact per-row fallback on "
                "non-UPLOAD source (heap=%d) — footprint offsets are NOT 512-aligned "
                "(S5 UB); upload through an UPLOAD staging buffer instead",
                (int)srcBuf->heapType);
        }
        const bool bc = isBlockCompressedFormat(fmt);
        for (UINT row = 0; row < rows; ++row) {
            const UINT yTop = (UINT)dstY + (bc ? row * 4u : row);
            const UINT rowHeight = bc ? std::min<UINT>(4u, (UINT)h - row * 4u) : 1u;
            D3D12_TEXTURE_COPY_LOCATION s{};
            s.pResource = srcBuf->resource.Get();
            s.Type = D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT;
            s.PlacedFootprint.Offset = srcOffset + (UINT64)row * srcRowBytes;
            s.PlacedFootprint.Footprint.Format = fmt;
            s.PlacedFootprint.Footprint.Width = (UINT)w;
            s.PlacedFootprint.Footprint.Height = rowHeight;
            s.PlacedFootprint.Footprint.Depth = 1;
            s.PlacedFootprint.Footprint.RowPitch = pitch;  // 至少让行距合法
            D3D12_TEXTURE_COPY_LOCATION d{};
            d.pResource = dstTex->resource.Get();
            d.Type = D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX;
            d.SubresourceIndex = subresource;
            ctx->commandList->CopyTextureRegion(&d, dstX, yTop, dstZ, &s, nullptr);
        }
        return true;
    }

    // 1) 暂存区：本命令列表内的 512 对齐 bump 分配（见 reservePackedCopyScratch）。
    //    偏移恒为 512 的倍数，因此可直接用作合法的 PlacedFootprint.Offset。
    ID3D12Resource* scratchRes = nullptr;
    UINT64 scratchOffset = 0;
    if (!reservePackedCopyScratch(ctx, total, &scratchRes, &scratchOffset, err)) {
        return false;
    }
    void* dstBase = nullptr;
    D3D12_RANGE writeRange{ (SIZE_T)scratchOffset, (SIZE_T)(scratchOffset + total) };
    if (FAILED(scratchRes->Map(0, &writeRange, &dstBase)) || !dstBase) {
        err = "copyBufferToTexture: staging Map failed";
        return false;
    }

    // 2) 读源。若 Java 侧已 map（mappedPtr 非空）就直接复用其基址，避免重复
    //    Map/Unmap 破坏它的映射次数。
    void* srcBase = srcBuf->mappedPtr;
    const bool mappedHere = (srcBase == nullptr);
    if (mappedHere) {
        D3D12_RANGE readRange{ (SIZE_T)srcOffset, (SIZE_T)needSrc };
        if (FAILED(srcBuf->resource->Map(0, &readRange, &srcBase)) || !srcBase) {
            scratchRes->Unmap(0, nullptr);
            err = "copyBufferToTexture: source Map failed";
            return false;
        }
    }

    // 3) 逐行重排：紧凑行距 → 256 对齐行距。这是唯一允许使用紧凑行距的地方；
    //    下发给 GPU 的 footprint 只用 pitch。Map 返回的是缓冲基址，必须自己加
    //    块内偏移（P26 记录过同样的坑）。
    repackCompactRows(static_cast<const char*>(srcBase) + srcOffset, srcRowBytes,
        static_cast<char*>(dstBase) + scratchOffset, pitch, rowBytes, rows);

    // 4) 解映射（源是自己 map 的必须配对 Unmap；暂存区也一定是自己 map 的）。
    scratchRes->Unmap(0, nullptr);
    if (mappedHere) srcBuf->resource->Unmap(0, nullptr);

    // 5) 一次合法拷贝：Offset=512 对齐、RowPitch=align256(rowBytes)。
    D3D12_TEXTURE_COPY_LOCATION src{};
    src.pResource = scratchRes;
    src.Type = D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT;
    src.PlacedFootprint.Offset = scratchOffset;
    src.PlacedFootprint.Footprint.Format = fmt;
    src.PlacedFootprint.Footprint.Width = (UINT)w;
    src.PlacedFootprint.Footprint.Height = (UINT)h;
    src.PlacedFootprint.Footprint.Depth = 1;
    src.PlacedFootprint.Footprint.RowPitch = pitch;
    D3D12_TEXTURE_COPY_LOCATION dst{};
    dst.pResource = dstTex->resource.Get();
    dst.Type = D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX;
    dst.SubresourceIndex = subresource;
    ctx->commandList->CopyTextureRegion(&dst, dstX, dstY, dstZ, &src, nullptr);

    // 6) 一次性/限流诊断（文件 sink）：证明这条合法路径被真实使用。没有调试层的
    //    机器上，这是"紧凑上传已改走合法 footprint"的唯一证据。
    static long long sRepacks = 0;
    const long long n = ++sRepacks;
    if (n <= 5 || (n % 600) == 0) {
        diagLogLine("dx12-device: copyBufferToTexture packed-copy repack #%lld "
            "(%dx%d fmt=%d srcPitch=%u pitch=%u rows=%u scratchOff=%llu)", n, w, h,
            (int)fmt, srcRowBytes, pitch, rows, (unsigned long long)scratchOffset);
    }

    // 7) 暂存区归命令列表所有：releasePackedCopyScratch 在 endCommandList 时整批
    //    交给 destroyObject（fence 门控延迟释放）。这里绝不能立即释放。
    return true;
}

bool copyBufferToTexture(CommandContext* ctx, Dx12Object* srcBuf, long long srcOffset,
    int srcWidth, int srcHeight, Dx12Object* dstTex, int mip, int layer,
    int dstX, int dstY, int w, int h, std::string& err) {
    if (!ctx || !ctx->listOpen) { err = "copyBufferToTexture: no open command list"; return false; }
    if (!srcBuf || srcBuf->kind != Dx12Object::Kind::Buffer ||
        !dstTex || dstTex->kind != Dx12Object::Kind::Texture) {
        err = "copyBufferToTexture: invalid handle"; return false;
    }
    if (w <= 0 || h <= 0 || srcWidth <= 0 || srcHeight <= 0) {
        err = "copyBufferToTexture: non-positive size"; return false;
    }
    // S4：行距按格式语义算——BC 压缩格式是"块行距 = ceil(宽/4)*块字节数"，
    // 不是 texel 宽度 * 块字节数（旧代码对 BC7 放大 4 倍）。
    const UINT rowBytes = rowBytesFor(dstTex->dxgiFormat, (UINT)w);
    const UINT srcRowBytes = rowBytesFor(dstTex->dxgiFormat, (UINT)srcWidth);
    if (rowBytes == 0 || srcRowBytes == 0) {
        err = "copyBufferToTexture: zero row pitch (unsupported format)";
        return false;
    }

    // 整块直拷的合法条件（全部满足才允许单次 CopyTextureRegion）：
    //   RowPitch = srcRowBytes 是 256 的倍数；宽一致（源行距即目标行距）；
    //   Offset = srcOffset 是 512 的倍数。
    // 任一条不满足就交给 uploadCompactRowsToTexture 重排成合法 footprint。
    const bool aligned = packedCopyIsLegal(srcRowBytes, srcWidth, w, (UINT64)srcOffset);

    // 源范围自检：布局上 compact 行数 * 紧凑行距必须落在缓冲内（两条路径都适用）。
    {
        const UINT rows = rowCountFor(dstTex->dxgiFormat, (UINT)h);
        const UINT64 needSrc = (UINT64)srcOffset
            + (UINT64)(rows - 1) * (UINT64)srcRowBytes + (UINT64)rowBytes;
        if (srcBuf->size <= 0 || needSrc > (UINT64)srcBuf->size) {
            err = "copyBufferToTexture: source range out of bounds (need="
                + std::to_string((long long)needSrc) + " size="
                + std::to_string(srcBuf->size) + ")";
            return false;
        }
    }

    transitionBufferTo(ctx, srcBuf, D3D12_RESOURCE_STATE_COPY_SOURCE);
    transitionTextureTo(ctx, dstTex, D3D12_RESOURCE_STATE_COPY_DEST);

    // 3D 体积纹理的 subresource 只有 mip 一维，切片序号必须作为 dstZ 传入；
    // 2D 数组纹理才把 layer 编进 subresource。
    const bool isVolume =
        dstTex->resource->GetDesc().Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D;
    UINT subresource = isVolume
        ? (UINT)mip
        : (UINT)(mip + layer * dstTex->resource->GetDesc().MipLevels);
    UINT dstZ = isVolume ? (UINT)std::max(0, layer) : 0u;
    if (dstTex->usage & 16) {  // CUBEMAP_COMPATIBLE：确认 6 个面是否逐一上传
        DBG_LOG_DEBUG("copyBufferToTexture: CUBE dst=%p mip=%d layer=%d subres=%u srcOff=%lld srcW=%d srcH=%d w=%d h=%d rowBytes=%u srcRowBytes=%u aligned=%d",
            (void*)dstTex, mip, layer, subresource, (long long)srcOffset,
            srcWidth, srcHeight, w, h, rowBytes, srcRowBytes, (int)aligned);
    }
    if (aligned) {
        D3D12_TEXTURE_COPY_LOCATION src{};
        src.pResource = srcBuf->resource.Get();
        src.Type = D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT;
        src.PlacedFootprint.Offset = (UINT64)srcOffset;
        src.PlacedFootprint.Footprint.Format = dstTex->dxgiFormat;
        src.PlacedFootprint.Footprint.Width = (UINT)w;
        src.PlacedFootprint.Footprint.Height = (UINT)h;
        src.PlacedFootprint.Footprint.Depth = 1;
        src.PlacedFootprint.Footprint.RowPitch = srcRowBytes;
        D3D12_TEXTURE_COPY_LOCATION dst{};
        dst.pResource = dstTex->resource.Get();
        dst.Type = D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX;
        dst.SubresourceIndex = subresource;
        ctx->commandList->CopyTextureRegion(&dst, dstX, dstY, dstZ, &src, nullptr);
    } else if (!uploadCompactRowsToTexture(ctx, srcBuf, (UINT64)srcOffset, srcRowBytes,
                   rowBytes, dstTex, subresource, dstX, dstY, dstZ, w, h, err)) {
        // 目标已经进入 COPY_DEST，这里直接返回也必须把它还回 COMMON，
        // 否则下一帧的 Before=COMMON 假设不成立（与成功路径的收尾一致）。
        transitionTextureTo(ctx, dstTex, D3D12_RESOURCE_STATE_COMMON);
        return false;
    }
    // P11：目标纹理显式回切 COMMON（显式进入的 COPY_DEST 不会随命令列表完成
    // decay；回切后下一 command list 的 Before=COMMON 假设才成立）。
    transitionTextureTo(ctx, dstTex, D3D12_RESOURCE_STATE_COMMON);
    return true;
}

bool copyTextureToBuffer(CommandContext* ctx, Dx12Object* srcTex, int mip, int layer,
    int srcX, int srcY, int w, int h, Dx12Object* dstBuf, long long dstOffset,
    std::string& err) {
    if (!ctx || !ctx->listOpen) { err = "copyTextureToBuffer: no open command list"; return false; }
    if (!srcTex || srcTex->kind != Dx12Object::Kind::Texture ||
        !dstBuf || dstBuf->kind != Dx12Object::Kind::Buffer) {
        err = "copyTextureToBuffer: invalid handle"; return false;
    }
    if (w <= 0 || h <= 0) { err = "copyTextureToBuffer: non-positive size"; return false; }
    // S4：BC 压缩格式的行距 = ceil(宽/4)*块字节数（旧代码 w*block 放大 4 倍），
    // 且紧凑布局的行数是块行数 ceil(h/4)，不是 h。
    const DXGI_FORMAT fmt = srcTex->dxgiFormat;
    const UINT rowBytes = rowBytesFor(fmt, (UINT)w);
    const UINT rows = rowCountFor(fmt, (UINT)h);
    if (rowBytes == 0 || rows == 0) {
        err = "copyTextureToBuffer: zero row pitch (unsupported format)";
        return false;
    }

    transitionTextureTo(ctx, srcTex, D3D12_RESOURCE_STATE_COPY_SOURCE);
    transitionBufferTo(ctx, dstBuf, D3D12_RESOURCE_STATE_COPY_DEST);

    UINT subresource = (UINT)(mip + layer * srcTex->resource->GetDesc().MipLevels);
    // 客户端（Minecraft）按紧凑行距访问读回数据，且读回 buffer 只分配了
    // 紧凑大小（rowBytes*rows）。D3D12 要求 footprint RowPitch 为 256 的倍数、
    // Offset 为 512 的倍数，因此行距/起点未对齐时逐行紧凑拷贝（每行 Height=1）。
    //
    // 注意（S5 遗留，已知规格违反）：这条逐行路径的 Offset = dstOffset + row*rowBytes
    // 与 Footprint.RowPitch = rowBytes 都**不满足** 256/512 对齐要求，靠驱动宽容
    // 才正确。合法的读回要求目标 buffer 按 align256(rowBytes) 分配、且客户端按该
    // 行距读回——那是 Java 侧（readback buffer 分配契约）的改动，本文件无权单方面
    // 改变数据布局（会直接读错像素）。当前唯一调用方是启动自检的 8x8 RGBA8，
    // 因此保留现状 + 一次性告警，等 Java 侧契约一起改。
    constexpr UINT kPitchAlign = D3D12_TEXTURE_DATA_PITCH_ALIGNMENT;
    constexpr UINT kPlaceAlign = D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT;
    bool aligned = (rowBytes % kPitchAlign) == 0;
    if (!aligned || ((UINT64)dstOffset % (UINT64)kPlaceAlign) != 0) {
        static bool sWarnedUnalignedReadback = false;
        if (!sWarnedUnalignedReadback) {
            sWarnedUnalignedReadback = true;
            diagLogLine("dx12-device: copyTextureToBuffer compact per-row readback "
                "(%ux%u fmt=%d rowBytes=%u dstOff=%lld) — footprint RowPitch/Offset "
                "NOT 256/512 aligned (S5 UB by spec; needs a padded readback "
                "allocation)", (UINT)w, (UINT)h, (int)fmt, rowBytes, (long long)dstOffset);
        }
    }
    if (dstOffset < 0 ||
        (UINT64)dstOffset + (UINT64)rowBytes * (UINT64)rows > (UINT64)dstBuf->size) {
        err = "copyTextureToBuffer: destination buffer too small";
        return false;
    }

    D3D12_TEXTURE_COPY_LOCATION src{};
    src.pResource = srcTex->resource.Get();
    src.Type = D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX;
    src.SubresourceIndex = subresource;
    if (aligned) {
        D3D12_TEXTURE_COPY_LOCATION dst{};
        dst.pResource = dstBuf->resource.Get();
        dst.Type = D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT;
        dst.PlacedFootprint.Offset = (UINT64)dstOffset;
        dst.PlacedFootprint.Footprint.Format = fmt;
        dst.PlacedFootprint.Footprint.Width = (UINT)w;
        dst.PlacedFootprint.Footprint.Height = (UINT)h;
        dst.PlacedFootprint.Footprint.Depth = 1;
        dst.PlacedFootprint.Footprint.RowPitch = rowBytes;
        D3D12_BOX srcBox{ (UINT)srcX, (UINT)srcY, 0, (UINT)(srcX + w), (UINT)(srcY + h), 1 };
        ctx->commandList->CopyTextureRegion(&dst, 0, 0, 0, &src, &srcBox);
    } else {
        // 逐行拷贝：目标 buffer 紧凑布局，每行/每块行一段。
        const bool bc = isBlockCompressedFormat(fmt);
        for (UINT row = 0; row < rows; ++row) {
            const UINT yTop = (UINT)srcY + (bc ? row * 4u : row);
            const UINT rowHeight = bc ? std::min<UINT>(4u, (UINT)h - row * 4u) : 1u;
            D3D12_TEXTURE_COPY_LOCATION dst{};
            dst.pResource = dstBuf->resource.Get();
            dst.Type = D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT;
            dst.PlacedFootprint.Offset = (UINT64)dstOffset + (UINT64)row * rowBytes;
            dst.PlacedFootprint.Footprint.Format = fmt;
            dst.PlacedFootprint.Footprint.Width = (UINT)w;
            dst.PlacedFootprint.Footprint.Height = rowHeight;
            dst.PlacedFootprint.Footprint.Depth = 1;
            dst.PlacedFootprint.Footprint.RowPitch = rowBytes;
            D3D12_BOX srcBox{ (UINT)srcX, yTop, 0,
                (UINT)(srcX + w), yTop + rowHeight, 1 };
            ctx->commandList->CopyTextureRegion(&dst, 0, 0, 0, &src, &srcBox);
        }
    }
    // P11：源纹理显式回切 COMMON（显式进入的 COPY_SOURCE 不会随命令列表完成
    // decay；回切后下一 command list 的 Before=COMMON 假设才成立）。
    transitionTextureTo(ctx, srcTex, D3D12_RESOURCE_STATE_COMMON);
    return true;
}

bool copyTextureToTexture(CommandContext* ctx, Dx12Object* srcTex, Dx12Object* dstTex,
    int mip, int layer, int srcX, int srcY, int dstX, int dstY, int w, int h,
    std::string& err) {
    if (!ctx || !ctx->listOpen) { err = "copyTextureToTexture: no open command list"; return false; }
    if (!srcTex || srcTex->kind != Dx12Object::Kind::Texture ||
        !dstTex || dstTex->kind != Dx12Object::Kind::Texture) {
        err = "copyTextureToTexture: invalid handle"; return false;
    }
    if (w <= 0 || h <= 0) { err = "copyTextureToTexture: non-positive size"; return false; }
    if (srcTex->dxgiFormat != dstTex->dxgiFormat) {
        err = "copyTextureToTexture: format mismatch"; return false;
    }
    transitionTextureTo(ctx, srcTex, D3D12_RESOURCE_STATE_COPY_SOURCE);
    transitionTextureTo(ctx, dstTex, D3D12_RESOURCE_STATE_COPY_DEST);

    UINT srcSub = (UINT)(mip + layer * srcTex->resource->GetDesc().MipLevels);
    UINT dstSub = (UINT)(mip + layer * dstTex->resource->GetDesc().MipLevels);
    D3D12_TEXTURE_COPY_LOCATION src{};
    src.pResource = srcTex->resource.Get();
    src.Type = D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX;
    src.SubresourceIndex = srcSub;
    D3D12_TEXTURE_COPY_LOCATION dst{};
    dst.pResource = dstTex->resource.Get();
    dst.Type = D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX;
    dst.SubresourceIndex = dstSub;
    D3D12_BOX srcBox{ (UINT)srcX, (UINT)srcY, 0, (UINT)(srcX + w), (UINT)(srcY + h), 1 };
    ctx->commandList->CopyTextureRegion(&dst, dstX, dstY, 0, &src, &srcBox);
    // P11：src/dst 显式回切 COMMON（显式进入的 COPY_SOURCE/COPY_DEST 不会随
    // 命令列表完成 decay；回切后下一 command list 的 Before=COMMON 假设才成立）。
    transitionTextureTo(ctx, srcTex, D3D12_RESOURCE_STATE_COMMON);
    transitionTextureTo(ctx, dstTex, D3D12_RESOURCE_STATE_COMMON);
    return true;
}

bool beginRenderPass(CommandContext* ctx, Dx12Object* const* colorViews,
    int colorCount, const int* colorMips, const int* colorClearFlags,
    const float* clearColors,
    Dx12Object* depthView, int depthMip, int depthClearFlag, double depthClearValue,
    int x, int y, int w, int h, std::string& err) {
    if (!ctx || !ctx->listOpen) { err = "beginRenderPass: no open command list"; return false; }
    if (ctx->inRenderPass) { err = "beginRenderPass: render pass already open"; return false; }
    if (colorCount < 0) { err = "beginRenderPass: negative color count"; return false; }

    // P11：本 pass 的附件在 endRenderPass 时需显式回切 COMMON（见 endRenderPass），
    // 先清空上次记录（防御：上次 pass 未正常 end）。
    ctx->activeColorTargets.clear();
    ctx->activeColorTargetsTouched.clear();
    ctx->activeDepthTarget = nullptr;

    std::vector<D3D12_CPU_DESCRIPTOR_HANDLE> rtvs;
    rtvs.reserve((size_t)colorCount);
    for (int i = 0; i < colorCount; ++i) {
        Dx12Object* tex = colorViews[i];
        if (!tex) continue;  // withUnusedColorAttachment 占位
        if (tex->kind != Dx12Object::Kind::Texture || !(tex->usage & 8)) {
            err = "beginRenderPass: invalid color attachment (needs RENDER_ATTACHMENT)"; return false;
        }
        // P24：帧级瞬态 RTV（frameRtvHeap），每帧从 0 复用，不与 backbuffer RTV
        // 冲突。此前共用 rtvHeap + gNextRtv 导致每帧覆盖 surface 的 backbuffer RTV，
        // blit 的 OMSetRenderTargets 绑到颜色纹理 → 资源状态 0xC0 错误 → 黑屏。
        // P3b fix：RTV 绑定 view 的真实 mip slice（官方对每个 mipViews[level]
        // 发起 render pass 逐级写入图集 mip1..N）。P64：(资源, mip) 走缓存。
        int mip = colorMips ? colorMips[i] : 0;
        D3D12_CPU_DESCRIPTOR_HANDLE cpu{};
        if (!frameRtvFor(ctx, tex, mip, cpu, err)) return false;
        rtvs.push_back(cpu);
        ctx->activeColorTargets.push_back(tex);
        // P27：beginRenderPass 加载期可调用数千次，逐条 dbgLog 写文件拖死主线程，
        // 降级为 DBG_LOG_DEBUG（DX12_LOG_VERBOSE=1 才输出）。
        DBG_LOG_DEBUG("beginRenderPass color[%d] tex=%p rtv=%p mip=%d dims=%ux%u fmt=%d",
            i, (void*)tex, (void*)cpu.ptr, mip, (UINT)tex->resource->GetDesc().Width,
            (UINT)tex->resource->GetDesc().Height, (int)tex->dxgiFormat);
        transitionTextureTo(ctx, tex, D3D12_RESOURCE_STATE_RENDER_TARGET);
        if (colorClearFlags && colorClearFlags[i] && clearColors) {
            const float* c = clearColors + i * 4;
            ctx->commandList->ClearRenderTargetView(cpu, c, 0, nullptr);
            // P6 诊断：每 60 帧打印一次 clear 颜色（确认画面底色=clear 值）。
            static int rpDbg = 0;
            if ((++rpDbg % 60) == 1) {
                dbgLog("beginRenderPass clear[%d] = (%.3f, %.3f, %.3f, %.3f)",
                    i, (double)c[0], (double)c[1], (double)c[2], (double)c[3]);
            }
        }
    }

    D3D12_CPU_DESCRIPTOR_HANDLE dsv{};
    bool hasDsv = false;
    if (depthView) {
        if (depthView->kind != Dx12Object::Kind::Texture) {
            err = "beginRenderPass: invalid depth attachment"; return false;
        }
        // P3b fix：DSV 绑定真实 mip slice（默认 0，语义不变）。P64：(资源, mip) 走缓存。
        if (!frameDsvFor(ctx, depthView, depthMip, dsv, err)) return false;
        hasDsv = true;
        ctx->activeDepthTarget = depthView;
        transitionTextureTo(ctx, depthView, D3D12_RESOURCE_STATE_DEPTH_WRITE);
        // reverse-Z 修复：Minecraft 26.x 使用反向深度（depthFunc=GREATER_EQUAL），
        // 深度 clear 值为 0.0（远平面）。vanilla 在创建主渲染 pass 前已通过
        // clearDepthTexture(..., 0.0) pre-clear（同一 command encoder，顺序有保证），
        // 主 pass 的 depth attachment clearValue 为 empty → depthClearFlag=0（LOAD）。
        // 原 P21 在 LOAD 时无条件回退 clear=1.0，覆盖了 pre-clear 的 0.0，导致
        // GREATER_EQUAL 深度测试丢弃几乎所有片元 → 全黑屏。
        // 正确行为：LOAD 不 clear（保持 pre-clear 值），仅显式 CLEAR 时 clear。
        if (depthClearFlag) {
            ctx->commandList->ClearDepthStencilView(dsv,
                D3D12_CLEAR_FLAG_DEPTH | D3D12_CLEAR_FLAG_STENCIL,
                (FLOAT)depthClearValue, 0, 0, nullptr);
            // P27：降级（数千次 pass 调用 × 高频写文件）。
            DBG_LOG_DEBUG("beginRenderPass depth clear=explicit val=%.3f", (FLOAT)depthClearValue);
        } else {
            DBG_LOG_DEBUG("beginRenderPass depth load (no clear)");
        }
    }

    ctx->commandList->OMSetRenderTargets((UINT)rtvs.size(),
        rtvs.empty() ? nullptr : rtvs.data(), false, hasDsv ? &dsv : nullptr);
    D3D12_VIEWPORT vp{ (FLOAT)x, (FLOAT)y, (FLOAT)w, (FLOAT)h, 0.0f, 1.0f };
    ctx->commandList->RSSetViewports(1, &vp);
    D3D12_RECT scissor{ x, y, x + w, y + h };
    ctx->commandList->RSSetScissorRects(1, &scissor);
    ctx->inRenderPass = 1;
    if (passFlowEnabled()) {
        std::string cols;
        for (Dx12Object* t : ctx->activeColorTargets) {
            if (!t || !t->resource) continue;
            D3D12_RESOURCE_STATES st = D3D12_RESOURCE_STATE_COMMON;
            auto it = ctx->resourceState.find(t->resource.Get());
            if (it != ctx->resourceState.end()) st = it->second;
            cols += " [" + objectDebugName(t->resource.Get()) + " tracked=" +
                stateNameFor(st) + "]";
        }
        diagLogLine("dx12-flow: pass-begin ctx=%p fence=%llu area=%d,%d %dx%d "
                    "depth=%s colors=%s", (void*)ctx,
            (unsigned long long)ctx->fenceValue, x, y, w, h,
            ctx->activeDepthTarget ? objectDebugName(ctx->activeDepthTarget->resource.Get()).c_str()
                                   : "none",
            cols.empty() ? "none" : cols.c_str());
    }
    // P6 诊断：确认渲染 pass 绑定的附件（blit 源纹理应出现在 color[0]）。
    // P27：降级为 DBG_LOG_DEBUG（数千次 pass 调用 × 高频写文件拖死主线程）。
    DBG_LOG_DEBUG("beginRenderPass: ctx=%p colorCount=%d area=%d,%d %dx%d depth=%s",
        (void*)ctx, colorCount, x, y, w, h, depthView ? "yes" : "no");
    for (int i = 0; i < colorCount; ++i) {
        if (colorViews[i]) {
            auto* tex = colorViews[i];
            auto desc = tex->resource->GetDesc();
            const float* cc = clearColors ? (clearColors + i * 4) : nullptr;
            DBG_LOG_DEBUG("beginRenderPass color[%d] tex=%p dims=%ux%u fmt=%d clear=(%.3f,%.3f,%.3f,%.3f)",
                i, (void*)tex, (UINT)desc.Width, (UINT)desc.Height,
                (int)tex->dxgiFormat,
                cc ? (double)cc[0] : 0.0, cc ? (double)cc[1] : 0.0,
                cc ? (double)cc[2] : 0.0, cc ? (double)cc[3] : 0.0);
            // BUG-01 fix：diag loop 只打印日志，不再重复 push_back（主循环 L1701 已添加）。
        }
    }
    return true;
}

bool endRenderPass(CommandContext* ctx, std::string& err) {
    if (!ctx) { err = "endRenderPass: null ctx"; return false; }
    if (!ctx->inRenderPass) return true;  // 幂等
    DBG_LOG_DEBUG("endRenderPass: ctx=%p", (void*)ctx);
    // P11 修复：附件必须显式回切 COMMON。D3D12 的 RENDER_TARGET/DEPTH_WRITE 属
    // "非可提升状态"，命令列表执行完成时【不会】隐式 decay 回 COMMON（只有
    // COPY_SOURCE/COPY_DEST/UAV 等可提升状态才会）。若此处不显式回切，下一
    // command list 的 beginRenderPass/blit 会按 COMMON 写 barrier 的 Before 状态，
    // 与资源实际状态错配 → 每帧验证 ERROR（"Before state ... does not match"）→
    // GPU 状态错乱 → TDR 冻结（游戏挂死，启动器同 GPU 渲染也卡死）。
    // transitionTextureTo 按本 list 已跟踪状态回切（进入时为 RENDER_TARGET/
    // DEPTH_WRITE），from==to 时自动跳过，幂等。
    for (Dx12Object* tex : ctx->activeColorTargets) {
        if (tex) transitionTextureTo(ctx, tex, D3D12_RESOURCE_STATE_COMMON);
    }
    if (ctx->activeDepthTarget) {
        transitionTextureTo(ctx, ctx->activeDepthTarget, D3D12_RESOURCE_STATE_COMMON);
    }
    // P6 诊断：记录 endRenderPass 前绑定的颜色附件，便于确认渲染目标正确性。
    // P27：降级为 DBG_LOG_DEBUG（数千次 pass 调用 × 高频写文件拖死主线程）。
    if (ctx->activeColorTargets.size() > 0) {
        for (Dx12Object* tex : ctx->activeColorTargets) {
            if (tex && tex->resource) {
                auto desc = tex->resource->GetDesc();
                DBG_LOG_DEBUG("endRenderPass colorAttach tex=%p dims=%ux%u fmt=%d touched=%d",
                    (void*)tex, (UINT)desc.Width, (UINT)desc.Height,
                    (int)tex->dxgiFormat,
                    (int)std::distance(ctx->activeColorTargets.begin(),
                        std::find(ctx->activeColorTargets.begin(), ctx->activeColorTargets.end(), tex)));
            }
        }
    }
    ctx->activeColorTargets.clear();
    ctx->activeColorTargetsTouched.clear();
    ctx->activeDepthTarget = nullptr;
    ctx->inRenderPass = 0;
    if (passFlowEnabled()) {
        diagLogLine("dx12-flow: pass-end ctx=%p fence=%llu",
            (void*)ctx, (unsigned long long)ctx->fenceValue);
    }
    return true;
}

// ---------------------------------------------------------------------------
// Timestamp query pool（P3）
// ---------------------------------------------------------------------------

QueryPool* createQueryPool(int size, std::string& err) {
    if (!ensureDevice(err)) return nullptr;
    if (size <= 0) { err = "createQueryPool: size must be positive"; return nullptr; }
    D3D12_QUERY_HEAP_DESC desc{};
    desc.Type = D3D12_QUERY_HEAP_TYPE_TIMESTAMP;
    desc.Count = (UINT)size;
    auto pool = std::make_unique<QueryPool>();
    if (FAILED(gCtx.device->CreateQueryHeap(&desc, IID_PPV_ARGS(&pool->heap)))) {
        err = "createQueryPool: CreateQueryHeap failed"; return nullptr;
    }
    pool->size = size;
    return pool.release();
}

void destroyQueryPool(QueryPool* pool) {
    delete pool;
}

bool writeTimestampToPool(CommandContext* ctx, QueryPool* pool, int index,
    std::string& err) {
    if (!ctx || !ctx->listOpen) { err = "writeTimestampToPool: no open command list"; return false; }
    if (!pool || index < 0 || index >= pool->size) {
        err = "writeTimestampToPool: invalid index"; return false;
    }
    ctx->commandList->EndQuery(pool->heap.Get(), D3D12_QUERY_TYPE_TIMESTAMP, (UINT)index);
    return true;
}

bool readQueryValue(QueryPool* pool, int index, long long& out, std::string& err) {
    return readQueryValues(pool, index, 1, &out, err);
}

bool readQueryValues(QueryPool* pool, int start, int count, long long* out,
    std::string& err) {
    return resolveQuery(pool, start, count, out, err);
}

unsigned long long getTimestampFrequency() {
    return gCtx.timestampFrequency;
}

// ---- reusable GPU timer (see dx12_device.h) --------------------------------
bool gpuTimerBegin(CommandContext* ctx, GpuTimer& t, int slot0) {
    if (!ctx || !ctx->listOpen) return false;
    if (t.t0Written) return false;
    if (!t.pool) {
        std::string e;
        t.pool = createQueryPool(8, e);
        if (!t.pool) return false;
    }
    if ((t.tick++ % 120u) != 0u) return false;
    std::string e;
    if (!writeTimestampToPool(ctx, t.pool, slot0, e)) return false;
    t.t0Written = true;
    return true;
}

void gpuTimerEnd(CommandContext* ctx, GpuTimer& t, int slot1) {
    if (!t.t0Written || !ctx || !ctx->listOpen) return;
    std::string e;
    if (writeTimestampToPool(ctx, t.pool, slot1, e)) {
        t.t0Written = false;
        t.pending = true;
    }
}

void gpuTimerPoll(GpuTimer& t) {
    if (!t.pending || !t.pool) return;
    long long v[2] = {0, 0};
    std::string e;
    if (readQueryValues(t.pool, 0, 2, v, e)) {
        const unsigned long long f = getTimestampFrequency();
        if (f > 0 && v[1] >= v[0]) {
            const double ms = (double)(v[1] - v[0]) * 1000.0 / (double)f;
            if (ms >= 0.0 && ms < 1000.0) {
                t.lastMs = ms;
                t.sumMs += ms;
                ++t.n;
            }
        }
    }
    t.pending = false;
}

// ---------------------------------------------------------------------------
// P4: 图形管线（D3DCompile + root signature + 双 PSO）
// ---------------------------------------------------------------------------

namespace {

// MC BlendFactor ordinal -> D3D12_BLEND（枚举声明顺序）
D3D12_BLEND toD3d12BlendFactor(uint8_t f) {
    switch (f) {
        case 0: return D3D12_BLEND_BLEND_FACTOR;      // CONSTANT_ALPHA
        case 1: return D3D12_BLEND_BLEND_FACTOR;      // CONSTANT_COLOR
        case 2: return D3D12_BLEND_DEST_ALPHA;        // DST_ALPHA
        case 3: return D3D12_BLEND_DEST_COLOR;        // DST_COLOR
        case 4: return D3D12_BLEND_ONE;               // ONE
        case 5: return D3D12_BLEND_INV_BLEND_FACTOR;  // ONE_MINUS_CONSTANT_ALPHA
        case 6: return D3D12_BLEND_INV_BLEND_FACTOR;  // ONE_MINUS_CONSTANT_COLOR
        case 7: return D3D12_BLEND_INV_DEST_ALPHA;    // ONE_MINUS_DST_ALPHA
        case 8: return D3D12_BLEND_INV_DEST_COLOR;    // ONE_MINUS_DST_COLOR
        case 9: return D3D12_BLEND_INV_SRC_ALPHA;     // ONE_MINUS_SRC_ALPHA
        case 10: return D3D12_BLEND_INV_SRC_COLOR;    // ONE_MINUS_SRC_COLOR
        case 11: return D3D12_BLEND_SRC_ALPHA;        // SRC_ALPHA
        case 12: return D3D12_BLEND_SRC_ALPHA_SAT;    // SRC_ALPHA_SATURATE
        case 13: return D3D12_BLEND_SRC_COLOR;        // SRC_COLOR
        case 14: return D3D12_BLEND_ZERO;             // ZERO
        default: return D3D12_BLEND_ONE;
    }
}

// MC BlendOp ordinal -> D3D12_BLEND_OP
D3D12_BLEND_OP toD3d12BlendOp(uint8_t op) {
    switch (op) {
        case 0: return D3D12_BLEND_OP_ADD;            // ADD
        case 1: return D3D12_BLEND_OP_SUBTRACT;       // SUBTRACT
        case 2: return D3D12_BLEND_OP_REV_SUBTRACT;   // REVERSE_SUBTRACT
        case 3: return D3D12_BLEND_OP_MIN;            // MIN
        case 4: return D3D12_BLEND_OP_MAX;            // MAX
        default: return D3D12_BLEND_OP_ADD;
    }
}

// MC CompareOp ordinal -> D3D12_COMPARISON_FUNC
D3D12_COMPARISON_FUNC toD3d12Compare(uint8_t c) {
    switch (c) {
        case 0: return D3D12_COMPARISON_FUNC_ALWAYS;         // ALWAYS_PASS
        case 1: return D3D12_COMPARISON_FUNC_LESS;           // LESS_THAN
        case 2: return D3D12_COMPARISON_FUNC_LESS_EQUAL;     // LESS_THAN_OR_EQUAL
        case 3: return D3D12_COMPARISON_FUNC_EQUAL;          // EQUAL
        case 4: return D3D12_COMPARISON_FUNC_NOT_EQUAL;      // NOT_EQUAL
        case 5: return D3D12_COMPARISON_FUNC_GREATER_EQUAL;  // GREATER_THAN_OR_EQUAL
        case 6: return D3D12_COMPARISON_FUNC_GREATER;        // GREATER_THAN
        case 7: return D3D12_COMPARISON_FUNC_NEVER;          // NEVER_PASS
        default: return D3D12_COMPARISON_FUNC_ALWAYS;
    }
}

// MC PrimitiveTopology ordinal -> D3D12_PRIMITIVE_TOPOLOGY_TYPE
D3D12_PRIMITIVE_TOPOLOGY_TYPE toTopologyType(int t) {
    switch (t) {
        case 0: case 1: case 2: return D3D12_PRIMITIVE_TOPOLOGY_TYPE_LINE;   // LINES/DEBUG_LINES/DEBUG_LINE_STRIP
        case 3: return D3D12_PRIMITIVE_TOPOLOGY_TYPE_POINT;                  // POINTS
        default: return D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE;              // TRIANGLES/STRIP/FAN/QUADS
    }
}

// MC PrimitiveTopology ordinal -> 命令列表级 D3D_PRIMITIVE_TOPOLOGY。
// D3D12 命令列表初始 topology 是 UNDEFINED，任何 draw 前必须 IASetPrimitiveTopology，
// 否则 GPU 丢弃全部图元（纯 clear 色黑屏根因）。QUADS 无原生支持，回退 TRIANGLELIST。
D3D12_PRIMITIVE_TOPOLOGY toPrimitiveTopology(int t) {
    switch (t) {
        case 0: case 1: return D3D_PRIMITIVE_TOPOLOGY_LINELIST;     // LINES/DEBUG_LINES
        case 2: return D3D_PRIMITIVE_TOPOLOGY_LINESTRIP;            // DEBUG_LINE_STRIP
        case 3: return D3D_PRIMITIVE_TOPOLOGY_POINTLIST;            // POINTS
        case 5: return D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP;        // TRIANGLE_STRIP
        case 6: return D3D_PRIMITIVE_TOPOLOGY_TRIANGLEFAN;          // TRIANGLE_FAN
        case 7: return D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST;         // QUADS（不支持，回退）
        default: return D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST;        // TRIANGLES 等
    }
}

bool compileShaderBytecode(const std::vector<uint8_t>& src, const char* stageName,
    const char* target, ComPtr<ID3DBlob>& out, std::string& err) {
    ComPtr<ID3DBlob> errBlob;
    HRESULT hr = D3DCompile(src.data(), src.size(), stageName, nullptr, nullptr,
        "main", target, 0, 0, &out, &errBlob);
    if (FAILED(hr)) {
        std::string msg;
        if (errBlob && errBlob->GetBufferSize() > 0) {
            const char* m = static_cast<const char*>(errBlob->GetBufferPointer());
            msg.assign(m, errBlob->GetBufferSize());
        }
        err = std::string("D3DCompile(") + target + ") hr=0x" + hrText(hr)
            + (msg.empty() ? "" : "\n" + msg);
        std::fprintf(stderr, "[dx12] COMPILE FAIL %s\n%s\n", target, msg.c_str());
        return false;
    }
    return true;
}

// ---------------------------------------------------------------------------
// ERROR 690 fix：编译后 DXBC 的资源寄存器反射。
//
// root signature 目前完全由 Java 侧 PipelineDesc::Binding 表构建。若着色器还
// 静态使用了表里没有的 SRV/UAV 寄存器，CreateGraphicsPipelineState 直接以
//   "Root Signature doesn't match Pixel Shader: Shader SRV descriptor range
//    (BaseShaderRegister=N ...) is not fully bound in root signature"
// 拒绝该 PSO（调试层 ERROR 690）。本机实测是 26.4 的三条可选管线
// blit_depth_bounds / oit_composite / oit_depth_bounds_cull：它们的 GLSL 使用
// subpassInput（input attachment），spvc 的 HLSL 后端把它输出成 Texture2D tN，
// 而 Java 绑定表只列 bind-group uniform，没有 input attachment 条目。
//
// 修复必须成对：这里把缺失寄存器追加进 root signature 的 SRV/UAV 表；运行时
// pushDescriptors 在表尾按同样顺序写 NULL 描述符（见 Dx12Pipeline::
// extraSrvCount/extraUavCount）。只加 range 不填描述符 = 越界读堆，比 690 更糟。
// ---------------------------------------------------------------------------
struct ShaderRegUse {
    UINT reg = 0;
    std::string name;
};

struct ShaderResourceUse {
    std::vector<ShaderRegUse> srv;      // register(tN)
    std::vector<ShaderRegUse> uav;      // register(uN)
    std::vector<ShaderRegUse> cbv;      // register(bN)
    std::vector<ShaderRegUse> sampler;  // register(sN)
};

bool reflectShaderResourceUse(ID3DBlob* blob, ShaderResourceUse& out) {
    if (!blob) return false;
    ComPtr<ID3D11ShaderReflection> refl;
    const HRESULT rhr = D3DReflect(blob->GetBufferPointer(), blob->GetBufferSize(),
        IID_ID3D11ShaderReflection, reinterpret_cast<void**>(refl.GetAddressOf()));
    if (FAILED(rhr) || !refl) return false;
    D3D11_SHADER_DESC sd{};
    if (FAILED(refl->GetDesc(&sd))) return false;
    for (UINT i = 0; i < sd.BoundResources; ++i) {
        D3D11_SHADER_INPUT_BIND_DESC bd{};
        if (FAILED(refl->GetResourceBindingDesc(i, &bd))) continue;
        ShaderRegUse use{};
        use.reg = (UINT)bd.BindPoint;
        use.name = bd.Name ? bd.Name : "";
        switch (bd.Type) {
            case D3D_SIT_CBUFFER:
                out.cbv.push_back(use);
                break;
            case D3D_SIT_TEXTURE:
            case D3D_SIT_STRUCTURED:
            case D3D_SIT_BYTEADDRESS:
            case D3D_SIT_TBUFFER:
                out.srv.push_back(use);
                break;
            case D3D_SIT_SAMPLER:
                out.sampler.push_back(use);
                break;
            case D3D_SIT_UAV_RWTYPED:
            case D3D_SIT_UAV_RWSTRUCTURED:
            case D3D_SIT_UAV_RWBYTEADDRESS:
            case D3D_SIT_UAV_APPEND_STRUCTURED:
            case D3D_SIT_UAV_CONSUME_STRUCTURED:
            case D3D_SIT_UAV_RWSTRUCTURED_WITH_COUNTER:
                out.uav.push_back(use);
                break;
            default:
                break;  // RTACCELERATIONSTRUCTURE 等此路径不出现
        }
    }
    return true;
}

}  // namespace

// D3D12 的混合只支持可混合格式（UNORM / SNORM / 16 位浮点 / sRGB 等）；整数格式和
// 32 位浮点格式（R32_FLOAT、R32G32B32A32_FLOAT、全部 *_UINT/*_SINT）不可混合，
// CreateGraphicsPipelineState 对"在不可混合格式上启用混合"的 PSO 直接返回
// E_INVALIDARG。26.4 新增的 OIT / 深度边界管线（oit_composite、
// oit_depth_bounds_cull、blit_depth_bounds）使用这类附件，因此需要在建 PSO 前
// 把 BlendEnable 关掉，而不是让整条管线创建失败。
static bool isBlendableFormat(DXGI_FORMAT fmt) {
    switch (fmt) {
        case DXGI_FORMAT_UNKNOWN: return true;  // 未使用槽位，无所谓
        // 32 位浮点：不可混合。
        case DXGI_FORMAT_R32G32B32A32_FLOAT:
        case DXGI_FORMAT_R32G32B32_FLOAT:
        case DXGI_FORMAT_R32G32_FLOAT:
        case DXGI_FORMAT_R32_FLOAT:
            return false;
        // 整数格式：不可混合。
        case DXGI_FORMAT_R8_UINT: case DXGI_FORMAT_R8_SINT:
        case DXGI_FORMAT_R8G8_UINT: case DXGI_FORMAT_R8G8_SINT:
        case DXGI_FORMAT_R8G8B8A8_UINT: case DXGI_FORMAT_R8G8B8A8_SINT:
        case DXGI_FORMAT_R16_UINT: case DXGI_FORMAT_R16_SINT:
        case DXGI_FORMAT_R16G16_UINT: case DXGI_FORMAT_R16G16_SINT:
        case DXGI_FORMAT_R16G16B16A16_UINT: case DXGI_FORMAT_R16G16B16A16_SINT:
        case DXGI_FORMAT_R32_UINT: case DXGI_FORMAT_R32_SINT:
        case DXGI_FORMAT_R32G32_UINT: case DXGI_FORMAT_R32G32_SINT:
        case DXGI_FORMAT_R32G32B32A32_UINT: case DXGI_FORMAT_R32G32B32A32_SINT:
        case DXGI_FORMAT_R10G10B10A2_UINT:
            return false;
        default:
            return true;
    }
}

// ERROR 690 fix 的收尾策略（配合 createGraphicsPipeline 里的 DXBC 反射）：
// root signature 已按反射补齐、PSO 两个变体也都创建成功（690 消失，证明签名与
// 着色器确实匹配），但若该管线额外需要的 SRV/UAV 是本后端无法提供真实数据的
// （26.4 subpassInput / input-attachment 链：Java 绑定表没有条目，渲染 pass 后端
// 也没有 subpass 通路），仍返回无效 handle，保持前端 "handle==0 -> 不绘制" 的既有
// 契约。用 NULL 描述符把 oit_composite 之类单独画出来只会污染帧（D3D12 没有
// depth-bounds 测试），比跳过更糟。PSO 由 unique_ptr 析构，不泄漏。
static Dx12Pipeline* finishGraphicsPipeline(std::unique_ptr<Dx12Pipeline>& holder) {
    Dx12Pipeline* p = holder.get();
    if (!p) return nullptr;
    // 538 归因：PSO 命名（调试层消息里可看到 pipeline 指针）。
    if (gDebugObjectNames) {
        setDebugNameUtf8(p->withDepth.Get(), "dx12-pso-withDepth pipeline=%p extraSrv=%u",
            (void*)p, p->extraSrvCount);
        setDebugNameUtf8(p->withoutDepth.Get(), "dx12-pso-withoutDepth pipeline=%p extraSrv=%u",
            (void*)p, p->extraSrvCount);
    }
    if (p->extraSrvCount || p->extraUavCount) {
        diagLogLine("dx12-device: createGraphicsPipeline SKIP-POLICY: root signature "
                    "now covers the shader's extra SRV/UAV registers (extra_srv=%u "
                    "extra_uav=%u) and the withDepth PSO was created successfully; "
                    "pipeline still returns an invalid handle because this backend has "
                    "no subpass/input-attachment binding path (frontend contract: "
                    "handle==0 -> do not draw). ERROR 690 is gone because the root "
                    "signature now matches the shader; only one PSO variant is built, "
                    "so no new WARNING 680 from a DSV=UNKNOWN depth-writing PS.",
            p->extraSrvCount, p->extraUavCount);
        return nullptr;
    }
    return holder.release();
}

Dx12Pipeline* createGraphicsPipeline(const PipelineDesc& desc, std::string& err) {
    if (!ensureDevice(err)) return nullptr;

    std::vector<uint8_t> vsBytes = desc.vsBytes;
    std::vector<uint8_t> psBytes = desc.psBytes;
    // P7 诊断：打印前 2 个真实管线 HLSL（stderr 输出，帮助排查着色器数据流问题）
    {
        static int hlslDump = 0;
        if (hlslDump < 2) {
            ++hlslDump;
            std::string vsStr((const char*)vsBytes.data(), vsBytes.size());
            std::string psStr((const char*)psBytes.data(), psBytes.size());
            std::fprintf(stderr,
                "[dx12] === HLSL #%d vs (%zuB) ===\n%s\n"
                "[dx12] === HLSL #%d ps (%zuB) ===\n%s\n",
                hlslDump, vsBytes.size(), vsStr.c_str(),
                hlslDump, psBytes.size(), psStr.c_str());
        }
    }
    // 1) HLSL -> DXBC（vs_5_1 / ps_5_1，入口 main）
    ComPtr<ID3DBlob> vsBlob, psBlob;
    if (!compileShaderBytecode(vsBytes, "vertex", "vs_5_1", vsBlob, err)) return nullptr;
    if (!compileShaderBytecode(psBytes, "fragment", "ps_5_1", psBlob, err)) return nullptr;

    // 2) root signature：CBV 走 root descriptor（每 draw 直接
    //    SetGraphicsRootConstantBufferView，地址烘焙进命令列表，零描述符堆写入）；
    //    SRV 汇入单个 descriptor table（每批只写一次 + 一次
    //    SetGraphicsRootDescriptorTable）+ static sampler（仅 SAMPLED_IMAGE 条目）。
    //    root 参数索引：第 k 个 CBV -> k（按 binding 顺序稠密编号），SRV 表 -> cbvCount。
    //    shader register 仍取 binding 的 reg（= 条目序号），与 HLSL 声明一一对应。
    std::vector<uint8_t> cbvRegs;
    std::vector<D3D12_DESCRIPTOR_RANGE> srvRanges;
    std::vector<D3D12_DESCRIPTOR_RANGE> uavRanges;
    std::vector<D3D12_STATIC_SAMPLER_DESC> staticSamplers;
    cbvRegs.reserve(desc.bindings.size());
    srvRanges.reserve(desc.bindings.size());
    uavRanges.reserve(4);
    for (const PipelineDesc::Binding& b : desc.bindings) {
        if (b.type == 0) {
            cbvRegs.push_back(b.reg);
            continue;
        }
        if (b.type == 5) {
            // UAV（SSBO）：单独一张描述符表，root 参数排在 SRV 表之后。
            D3D12_DESCRIPTOR_RANGE r{};
            r.NumDescriptors = 1;
            r.RegisterSpace = 0;
            r.OffsetInDescriptorsFromTableStart = D3D12_DESCRIPTOR_RANGE_OFFSET_APPEND;
            r.BaseShaderRegister = b.reg;
            r.RangeType = D3D12_DESCRIPTOR_RANGE_TYPE_UAV;
            uavRanges.push_back(r);
            continue;
        }
        D3D12_DESCRIPTOR_RANGE r{};
        r.NumDescriptors = 1;
        r.RegisterSpace = 0;
        r.OffsetInDescriptorsFromTableStart = D3D12_DESCRIPTOR_RANGE_OFFSET_APPEND;
        r.BaseShaderRegister = b.reg;
        r.RangeType = D3D12_DESCRIPTOR_RANGE_TYPE_SRV;
        srvRanges.push_back(r);
        if (b.type == 1 || b.type == 3 || b.type == 4 || b.type == 7) {
            D3D12_STATIC_SAMPLER_DESC s{};
            // type=1：原版渲染路径（point + WRAP），对齐 MC 默认采样器；
            // type=3：光影包后处理（linear + CLAMP），供全屏 pass 采样输入纹理；
            // type=4：体素 LOD（min/mag point + mip linear + CLAMP）。对齐 voxy 的
            //         GL_NEAREST_MIPMAP_LINEAR min + GL_NEAREST mag：放大时保留像素
            //         清晰度（linear 放大正是近处 LOD 发软的原因），mip 之间仍线性过渡。
            // type=7：光影包 3D 噪声卷（linear + WRAP），对应 .mcmeta 的 clamp=false。
            s.Filter = (b.type == 3 || b.type == 7)
                ? D3D12_FILTER_MIN_MAG_MIP_LINEAR
                : (b.type == 4 ? D3D12_FILTER_MIN_MAG_POINT_MIP_LINEAR
                               : D3D12_FILTER_MIN_MAG_MIP_POINT);
            if (b.type == 3 || b.type == 4) {
                s.AddressU = D3D12_TEXTURE_ADDRESS_MODE_CLAMP;
                s.AddressV = D3D12_TEXTURE_ADDRESS_MODE_CLAMP;
                s.AddressW = D3D12_TEXTURE_ADDRESS_MODE_CLAMP;
            } else {
                // 地址模式用 WRAP 对齐 MC 的默认采样器（AbstractTexture 为 REPEAT/REPEAT）。
                // 此前用 CLAMP 会让任何 UV 超出 [0,1] 的纹理采样退化到边缘像素：天气粒子
                // (rain/snow) 的 v = y*0.25 + offset 可达 16~40，被 CLAMP 后整根雨柱都取
                // 边缘行 → 渲染成贯穿屏幕的实心竖条（BUG：雨一条一条）。改为 WRAP 后 v 正常
                // 平铺，恢复短虚线雨滴。对 UV 已在 [0,1] 内的纹理（图集/字体/lightmap）
                // WRAP 与 CLAMP 等价，无副作用。
                s.AddressU = D3D12_TEXTURE_ADDRESS_MODE_WRAP;
                s.AddressV = D3D12_TEXTURE_ADDRESS_MODE_WRAP;
                s.AddressW = D3D12_TEXTURE_ADDRESS_MODE_WRAP;
            }
            s.MipLODBias = 0.0f;
            s.MaxAnisotropy = 1;
            s.ComparisonFunc = D3D12_COMPARISON_FUNC_NEVER;
            s.BorderColor = D3D12_STATIC_BORDER_COLOR_OPAQUE_BLACK;
            s.MinLOD = 0.0f;
            s.MaxLOD = D3D12_FLOAT32_MAX;
            s.ShaderRegister = b.reg;
            s.RegisterSpace = 0;
            s.ShaderVisibility = D3D12_SHADER_VISIBILITY_ALL;
            staticSamplers.push_back(s);
        }
    }
    // ERROR 690 fix：反射编译后的 DXBC，把 Java 绑定表没有、但着色器静态使用的
    // SRV/UAV 寄存器追加到下面的 descriptor table 尾部（pushDescriptors 在同样的
    // 位置写 NULL 描述符，见 Dx12Pipeline::extraSrvCount/extraUavCount）。
    std::vector<ShaderRegUse> extraSrvRegs;
    std::vector<ShaderRegUse> extraUavRegs;
    {
        ShaderResourceUse vsUse, psUse;
        const bool vsReflected = reflectShaderResourceUse(vsBlob.Get(), vsUse);
        const bool psReflected = reflectShaderResourceUse(psBlob.Get(), psUse);
        auto srvBound = [&srvRanges](UINT reg) {
            for (const D3D12_DESCRIPTOR_RANGE& r : srvRanges) {
                if (r.BaseShaderRegister == reg) return true;
            }
            return false;
        };
        auto uavBound = [&uavRanges](UINT reg) {
            for (const D3D12_DESCRIPTOR_RANGE& r : uavRanges) {
                if (r.BaseShaderRegister == reg) return true;
            }
            return false;
        };
        auto addRange = [](std::vector<D3D12_DESCRIPTOR_RANGE>& ranges, UINT reg,
                            D3D12_DESCRIPTOR_RANGE_TYPE type) {
            D3D12_DESCRIPTOR_RANGE r{};
            r.NumDescriptors = 1;
            r.RegisterSpace = 0;
            r.OffsetInDescriptorsFromTableStart = D3D12_DESCRIPTOR_RANGE_OFFSET_APPEND;
            r.BaseShaderRegister = reg;
            r.RangeType = type;
            ranges.push_back(r);
        };
        for (const ShaderResourceUse* use : {&vsUse, &psUse}) {
            for (const ShaderRegUse& res : use->srv) {
                if (srvBound(res.reg)) continue;
                bool dup = false;
                for (const ShaderRegUse& e : extraSrvRegs) dup = dup || (e.reg == res.reg);
                if (dup) continue;
                extraSrvRegs.push_back(res);
                addRange(srvRanges, res.reg, D3D12_DESCRIPTOR_RANGE_TYPE_SRV);
            }
            for (const ShaderRegUse& res : use->uav) {
                if (uavBound(res.reg)) continue;
                bool dup = false;
                for (const ShaderRegUse& e : extraUavRegs) dup = dup || (e.reg == res.reg);
                if (dup) continue;
                extraUavRegs.push_back(res);
                addRange(uavRanges, res.reg, D3D12_DESCRIPTOR_RANGE_TYPE_UAV);
            }
        }
        // CBV/sampler 缺失不在本修复范围内（CBV 走 root descriptor、采样器必须是
        // root signature 的静态采样器，两个都需要 Java 侧提供真实绑定才能填）。本机
        // 实测没有出现；若未来出现，这条日志给出准确的名字而不是只留下 690。
        {
            std::string miss;
            auto cbvKnown = [&cbvRegs](UINT reg) {
                for (uint8_t r : cbvRegs) if (r == reg) return true;
                return false;
            };
            auto samplerKnown = [&staticSamplers](UINT reg) {
                for (const D3D12_STATIC_SAMPLER_DESC& s : staticSamplers) {
                    if (s.ShaderRegister == reg) return true;
                }
                return false;
            };
            for (const ShaderResourceUse* use : {&vsUse, &psUse}) {
                for (const ShaderRegUse& res : use->cbv) {
                    if (!cbvKnown(res.reg)) {
                        miss += " b" + std::to_string(res.reg) + "=" + res.name;
                    }
                }
                for (const ShaderRegUse& res : use->sampler) {
                    if (!samplerKnown(res.reg)) {
                        miss += " s" + std::to_string(res.reg) + "=" + res.name;
                    }
                }
            }
            if (!miss.empty()) {
                diagLogLine("dx12-device: RS-REFLECT createGraphicsPipeline: shader uses "
                            "CBV/sampler registers not in the binding table:%s "
                            "(NOT auto-fixed; PSO creation will report 690)", miss.c_str());
            }
        }
        if (!extraSrvRegs.empty() || !extraUavRegs.empty()) {
            std::string detail;
            for (const ShaderRegUse& e : extraSrvRegs) {
                detail += " t" + std::to_string(e.reg) + "=" + e.name;
            }
            for (const ShaderRegUse& e : extraUavRegs) {
                detail += " u" + std::to_string(e.reg) + "=" + e.name;
            }
            diagLogLine("dx12-device: RS-REFLECT createGraphicsPipeline: vs_reflected=%d "
                        "ps_reflected=%d bindings=%zu extra_srv=%zu extra_uav=%zu [%s] "
                        "-> root signature SRV/UAV table extended, NULL descriptors "
                        "appended at draw time (690 fix)",
                vsReflected ? 1 : 0, psReflected ? 1 : 0, desc.bindings.size(),
                extraSrvRegs.size(), extraUavRegs.size(),
                detail.empty() ? " none" : detail.c_str());
        }
    }
    // srvRanges 必须先填满再取 data()（否则 params 内的指针会因扩容而悬空）。
    std::vector<D3D12_ROOT_PARAMETER> params;
    params.reserve(cbvRegs.size() + 1);
    for (uint8_t reg : cbvRegs) {
        D3D12_ROOT_PARAMETER p{};
        p.ParameterType = D3D12_ROOT_PARAMETER_TYPE_CBV;
        p.Descriptor.ShaderRegister = reg;
        p.Descriptor.RegisterSpace = 0;
        p.ShaderVisibility = D3D12_SHADER_VISIBILITY_ALL;
        params.push_back(p);
    }
    if (!srvRanges.empty()) {
        D3D12_ROOT_DESCRIPTOR_TABLE table{};
        table.NumDescriptorRanges = (UINT)srvRanges.size();
        table.pDescriptorRanges = srvRanges.data();
        D3D12_ROOT_PARAMETER p{};
        p.ParameterType = D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE;
        p.DescriptorTable = table;
        p.ShaderVisibility = D3D12_SHADER_VISIBILITY_ALL;
        params.push_back(p);
    }
    if (!uavRanges.empty()) {
        D3D12_ROOT_DESCRIPTOR_TABLE table{};
        table.NumDescriptorRanges = (UINT)uavRanges.size();
        table.pDescriptorRanges = uavRanges.data();
        D3D12_ROOT_PARAMETER p{};
        p.ParameterType = D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE;
        p.DescriptorTable = table;
        p.ShaderVisibility = D3D12_SHADER_VISIBILITY_ALL;
        params.push_back(p);
    }
    D3D12_ROOT_SIGNATURE_DESC rsDesc{};
    rsDesc.NumParameters = (UINT)params.size();
    rsDesc.pParameters = params.empty() ? nullptr : params.data();
    rsDesc.NumStaticSamplers = (UINT)staticSamplers.size();
    rsDesc.pStaticSamplers = staticSamplers.empty() ? nullptr : staticSamplers.data();
    rsDesc.Flags = D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT;

    ComPtr<ID3DBlob> rsBlob, rsErr;
    HRESULT hr = D3D12SerializeRootSignature(&rsDesc, D3D_ROOT_SIGNATURE_VERSION_1_0,
        &rsBlob, &rsErr);
    if (FAILED(hr)) {
        err = "createGraphicsPipeline: D3D12SerializeRootSignature hr=0x" + hrText(hr);
        return nullptr;
    }
    ComPtr<ID3D12RootSignature> rootSig;
    hr = gCtx.device->CreateRootSignature(0, rsBlob->GetBufferPointer(),
        rsBlob->GetBufferSize(), IID_PPV_ARGS(&rootSig));
    if (FAILED(hr)) {
        err = "createGraphicsPipeline: CreateRootSignature hr=0x" + hrText(hr);
        return nullptr;
    }

    // 3) 输入布局：语义名称来自 Java 侧 HLSL 解析；空串时回退到 TEXCOORD<location>
    //    D3D12 要求 SemanticName 不能以数字结尾，数字必须放在 SemanticIndex 字段。
    //    注意：SemanticName 是 const char*，必须指向持久化内存，不能指向局部 string 的 c_str()。
    std::vector<D3D12_INPUT_ELEMENT_DESC> inputLayout;
    inputLayout.reserve(desc.inputElements.size());
    std::vector<std::string> semanticStore;  // 持久化存储，防止 c_str() 悬空
    semanticStore.reserve(desc.inputElements.size());
    std::string inputDescStr;
    for (const PipelineDesc::InputElement& el : desc.inputElements) {
        D3D12_INPUT_ELEMENT_DESC ie{};
        // 解析 semantic：如 "TEXCOORD0" → name="TEXCOORD", index=0；"COLOR" → name="COLOR", index=0
        std::string baseName;
        UINT semanticIndex = 0;
        if (!el.semanticName.empty()) {
            const std::string& sn = el.semanticName;
            size_t lastNonDigit = sn.find_last_not_of("0123456789");
            if (lastNonDigit == std::string::npos) {
                // 全是数字（如 "0"），视为 index=0，name=""
                baseName = "";
            } else {
                baseName = sn.substr(0, lastNonDigit + 1);
                if (lastNonDigit + 1 < sn.size()) {
                    semanticIndex = (UINT)std::stoi(sn.substr(lastNonDigit + 1));
                }
            }
        } else {
            baseName = "TEXCOORD";
            semanticIndex = (UINT)el.location;
        }
        semanticStore.push_back(baseName);
        ie.SemanticName = semanticStore.back().c_str();
        ie.SemanticIndex = semanticIndex;
        ie.Format = toDxgiVertexFormat(el.format);
        // P26 debug: 打印 format ordinal -> DXGI enum + 字符串名
        auto dxgiFmtName = [](DXGI_FORMAT f) -> const char* {
            switch(f) {
                case DXGI_FORMAT_R8_UNORM:            return "R8_UNORM";
                case DXGI_FORMAT_R8_SNORM:            return "R8_SNORM";
                case DXGI_FORMAT_R8G8_UNORM:          return "R8G8_UNORM";
                case DXGI_FORMAT_R8G8_SNORM:          return "R8G8_SNORM";
                case DXGI_FORMAT_R8G8B8A8_UNORM:      return "R8G8B8A8_UNORM";
                case DXGI_FORMAT_R8G8B8A8_SNORM:      return "R8G8B8A8_SNORM";
                case DXGI_FORMAT_R16_UNORM:           return "R16_UNORM";
                case DXGI_FORMAT_R16G16_UNORM:        return "R16G16_UNORM";
                case DXGI_FORMAT_R16G16B16A16_UNORM:  return "R16G16B16A16_UNORM";
                case DXGI_FORMAT_R16G16B16A16_UINT:   return "R16G16B16A16_UINT";
                case DXGI_FORMAT_R32_UINT:            return "R32_UINT";
                case DXGI_FORMAT_R32G32_UINT:         return "R32G32_UINT";
                case DXGI_FORMAT_R32_FLOAT:           return "R32_FLOAT";
                case DXGI_FORMAT_R32G32_FLOAT:        return "R32G32_FLOAT";
                case DXGI_FORMAT_R32G32B32_FLOAT:     return "R32G32B32_FLOAT";
                case DXGI_FORMAT_R32G32B32A32_FLOAT:  return "R32G32B32A32_FLOAT";
                case DXGI_FORMAT_R16G16_FLOAT:        return "R16G16_FLOAT";
                case DXGI_FORMAT_R16_FLOAT:           return "R16_FLOAT";
                case DXGI_FORMAT_R10G10B10A2_UNORM:   return "R10G10B10A2_UNORM";
                case DXGI_FORMAT_R11G11B10_FLOAT:     return "R11G11B10_FLOAT";
                case DXGI_FORMAT_D32_FLOAT:           return "D32_FLOAT";
                case DXGI_FORMAT_D24_UNORM_S8_UINT:   return "D24_UNORM_S8_UINT";
                case DXGI_FORMAT_D16_UNORM:           return "D16_UNORM";
                case DXGI_FORMAT_R8G8B8A8_UINT:       return "R8G8B8A8_UINT";
                case DXGI_FORMAT_R8G8B8A8_SINT:       return "R8G8B8A8_SINT";
                default:                              return "UNKNOWN";
            }
        };
        std::fprintf(stderr, "[dx12] P26 DIAG: ord=%d -> dxgi_fmt=%u (%s) semantic=%s\n",
            el.format, (unsigned)ie.Format, dxgiFmtName(ie.Format), ie.SemanticName);
        ie.InputSlot = (UINT)el.binding;
        ie.AlignedByteOffset = (UINT)el.offset;
        if (el.stepRate > 0) {
            ie.InputSlotClass = D3D12_INPUT_CLASSIFICATION_PER_INSTANCE_DATA;
            ie.InstanceDataStepRate = (UINT)el.stepRate;
        } else {
            ie.InputSlotClass = D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA;
            ie.InstanceDataStepRate = 0;
        }
        char buf[128];
        snprintf(buf, sizeof(buf), "  loc=%d bind=%d fmt=%d off=%d stride=%d step=%d semantic=%s idx=%u\n",
            el.location, el.binding, el.format, el.offset, el.stride, el.stepRate,
            el.semanticName.empty() ? "(fallback TEXCOORD)" : el.semanticName.c_str(),
            semanticIndex);
        inputDescStr += buf;
        inputLayout.push_back(ie);
    }
    // 修正 stride：Java 侧 getVertexSize() 可能不准确，按 DXGI_FORMAT 实际字节数计算 end-offset。
    // 修正 stride：按 gpuFormat ordinal 直接算字节数，不依赖 DXGI 枚举值（某些 SDK 枚举值非标准）。
    auto ordinalByteSize = [](int ord) -> UINT {
        switch (ord) {
            case 36: return 12u; // RGB32_UINT
            case 37: return 12u; // RGB32_SINT
            case 45: return  8u; // RG32_FLOAT
            case 46: return 12u; // RGB32_FLOAT
            case 47: return 16u; // RGBA32_FLOAT
            case 44: return  4u; // R32_FLOAT
            case 40: return  2u; // R16_FLOAT
            case 41: return  4u; // RG16_FLOAT
            case 42: return  8u; // RGB16_FLOAT
            case 43: return  8u; // RGBA16_FLOAT
            case 48: return  4u; // RGB10A2_UNORM
            case 49: return  4u; // RGB10A2_UINT
            case 50: return  4u; // RG11B10_FLOAT
            case  0: return  1u; // R8_UNORM
            case  1: return  1u; // R8_SNORM
            case  2: return  2u; // RG8_UNORM
            case  3: return  2u; // RG8_SNORM
            case  4: return  4u; // RGB8_UNORM
            case  5: return  4u; // RGB8_SNORM
            case  6: return  4u; // RGBA8_UNORM
            case  7: return  4u; // RGBA8_SNORM
            case  8: return  2u; // R16_UNORM
            case  9: return  2u; // R16_SNORM
            case 10: return  4u; // RG16_UNORM
            case 11: return  4u; // RG16_SNORM
            case 12: return  8u; // RGB16_UNORM
            case 13: return  8u; // RGB16_SNORM
            case 14: return  8u; // RGBA16_UNORM
            case 15: return  8u; // RGBA16_SNORM
            case 16: return  1u; // R8_UINT
            case 17: return  1u; // R8_SINT
            case 18: return  2u; // RG8_UINT
            case 19: return  2u; // RG8_SINT
            case 20: return  4u; // RGB8_UINT
            case 21: return  4u; // RGB8_SINT
            case 22: return  4u; // RGBA8_UINT
            case 23: return  4u; // RGBA8_SINT
            case 24: return  2u; // R16_UINT
            case 25: return  2u; // R16_SINT
            case 26: return  4u; // RG16_UINT
            case 27: return  4u; // RG16_SINT
            case 28: return  8u; // RGB16_UINT
            case 29: return  8u; // RGB16_SINT
            case 30: return  8u; // RGBA16_UINT
            case 31: return  8u; // RGBA16_SINT
            case 32: return  4u; // R32_UINT
            case 33: return  4u; // R32_SINT
            case 34: return  8u; // RG32_UINT
            case 35: return  8u; // RG32_SINT
            case 38: return 16u; // RGBA32_UINT
            case 39: return 16u; // RGBA32_SINT
            case 51: return  4u; // D32_FLOAT
            case 52: return  4u; // D32_FLOAT_S8
            case 53: return  4u; // D24_UNORM_S8
            case 54: return  2u; // D16_UNORM
            default: return  4u; // fallback
        }
    };
    UINT correctedStride = 0;
    for (const PipelineDesc::InputElement& el : desc.inputElements) {
        DXGI_FORMAT dfmt = toDxgiVertexFormat(el.format);
        UINT sz = ordinalByteSize(el.format);
        UINT end = (UINT)el.offset + sz;
        if (end > correctedStride) correctedStride = end;
    }
    if (correctedStride > 0) {
        // 重新构建 inputLayout，语义名称从 semanticStore 恢复（避免悬空指针）。
        // 先清空 semanticStore 以便重新填充。
        semanticStore.clear();
        semanticStore.reserve(desc.inputElements.size());
        inputDescStr.clear();
        inputLayout.clear();
        for (size_t k = 0; k < desc.inputElements.size(); ++k) {
            const PipelineDesc::InputElement& el = desc.inputElements[k];
            D3D12_INPUT_ELEMENT_DESC ie{};
            std::string baseName;
            UINT semanticIndex = 0;
            if (!el.semanticName.empty()) {
                const std::string& sn = el.semanticName;
                size_t lastNonDigit = sn.find_last_not_of("0123456789");
                if (lastNonDigit == std::string::npos) {
                    baseName = "";
                } else {
                    baseName = sn.substr(0, lastNonDigit + 1);
                    if (lastNonDigit + 1 < sn.size()) {
                        semanticIndex = (UINT)std::stoi(sn.substr(lastNonDigit + 1));
                    }
                }
            } else {
                baseName = "TEXCOORD";
                semanticIndex = (UINT)el.location;
            }
            semanticStore.push_back(baseName);
            ie.SemanticName = semanticStore.back().c_str();
            ie.SemanticIndex = semanticIndex;
            ie.Format = toDxgiVertexFormat(el.format);
            // P26 debug (second loop)
            std::fprintf(stderr, "[dx12] P26 DIAG2: ord=%d -> dxgi_fmt=%u semantic=%s\n",
                el.format, (unsigned)ie.Format, ie.SemanticName);
            ie.InputSlot = (UINT)el.binding;
            ie.AlignedByteOffset = (UINT)el.offset;
            if (el.stepRate > 0) {
                ie.InputSlotClass = D3D12_INPUT_CLASSIFICATION_PER_INSTANCE_DATA;
                ie.InstanceDataStepRate = (UINT)el.stepRate;
            } else {
                ie.InputSlotClass = D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA;
                ie.InstanceDataStepRate = 0;
            }
            char buf[128];
            snprintf(buf, sizeof(buf), "  loc=%d bind=%d fmt=%d off=%d stride=%d step=%d semantic=%s idx=%u\n",
                el.location, el.binding, el.format, el.offset, correctedStride, el.stepRate,
                el.semanticName.empty() ? "(fallback TEXCOORD)" : el.semanticName.c_str(),
                semanticIndex);
            inputDescStr += buf;
            inputLayout.push_back(ie);
        }
    }
    dbgLogInfo("createGraphicsPipeline: inputElements=%zu\n%s",
        desc.inputElements.size(), inputDescStr.c_str());

    // 4) PSO 共享状态：混合 + 光栅化
    D3D12_BLEND_DESC blend{};
    blend.AlphaToCoverageEnable = FALSE;
    blend.IndependentBlendEnable = TRUE;
    int numRT = 0;
    for (int i = 0; i < desc.colorCount; ++i) {
        const PipelineDesc::ColorTarget& ct = desc.colorTargets[i];
        if (ct.format < 0) continue;  // 未使用槽位
        numRT = i + 1;
        const DXGI_FORMAT rtvFormat = toDxgiFormat(ct.format);
        D3D12_RENDER_TARGET_BLEND_DESC& rt = blend.RenderTarget[i];
        rt.BlendEnable = ct.blendEnabled;
        if (rt.BlendEnable && !isBlendableFormat(rtvFormat)) {
            // D3D12 只在 UNORM/SNORM/16F/sRGB 等可混合格式上接受 BlendEnable；整数格式和
            // 32 位浮点格式（R32_FLOAT / R32G32B32A32_FLOAT）不可混合，PSO 创建会直接
            // 返回 E_INVALIDARG。26.4 新增的 OIT/深度边界管线正好写到这类附件上。
            // 运行时也不可能对这类附件做混合，关掉混合即可让 PSO 成功创建。
            dbgLog("createGraphicsPipeline: rtv[%d] format %d is not blendable in D3D12; "
                   "blend disabled for this PSO",
                i, (int)rtvFormat);
            rt.BlendEnable = FALSE;
        }
        rt.LogicOpEnable = FALSE;
        rt.SrcBlend = toD3d12BlendFactor(ct.srcColor);
        rt.DestBlend = toD3d12BlendFactor(ct.dstColor);
        rt.BlendOp = toD3d12BlendOp(ct.colorOp);
        rt.SrcBlendAlpha = toD3d12BlendFactor(ct.srcAlpha);
        rt.DestBlendAlpha = toD3d12BlendFactor(ct.dstAlpha);
        rt.BlendOpAlpha = toD3d12BlendOp(ct.alphaOp);
        rt.LogicOp = D3D12_LOGIC_OP_NOOP;
        rt.RenderTargetWriteMask = ct.writeMask;  // MC 掩码位序与 D3D12 一致（R=1,G=2,B=4,A=8）
    }

    D3D12_RASTERIZER_DESC rs{};
    rs.FillMode = (desc.polygonMode == 1) ? D3D12_FILL_MODE_WIREFRAME : D3D12_FILL_MODE_SOLID;
    rs.CullMode = desc.cullEnabled ? D3D12_CULL_MODE_BACK : D3D12_CULL_MODE_NONE;
    // MC 前端为逆时针（官方 Vulkan frontFace=CCW），D3D12 默认按顺时针判定，需翻转。
    rs.FrontCounterClockwise = TRUE;
    rs.DepthBias = 0;                    // P6 细化 depthBiasConstant/ScaleFactor
    rs.DepthBiasClamp = 0.0f;
    rs.SlopeScaledDepthBias = 0.0f;
    rs.DepthClipEnable = TRUE;
    rs.MultisampleEnable = FALSE;
    rs.AntialiasedLineEnable = FALSE;
    rs.ForcedSampleCount = 0;
    rs.ConservativeRaster = D3D12_CONSERVATIVE_RASTERIZATION_MODE_OFF;

    // 5) 双 PSO：withDepth 总是创建（DSV=D32_FLOAT，镜像官方 depthAttachmentFormat=126）；
    //    仅当管线无深度状态时再创建 withoutDepth（DSV=UNKNOWN，无深度附件）。
    auto pipeline = std::make_unique<Dx12Pipeline>();
    pipeline->rootSignature = rootSig;
    pipeline->topology = desc.topology;
    // 690 fix：记录表尾追加的 NULL 描述符槽位数，pushDescriptors 按同一顺序填。
    pipeline->extraSrvCount = (UINT)extraSrvRegs.size();
    pipeline->extraUavCount = (UINT)extraUavRegs.size();
    // 538/690 归因（仅调试层会话）：把 native pipeline 指针写进 dll-diag.log。
    // Java latest.log 的 "COMPILE OK (handle=N)" 用的是同一个数字，两条日志合起来
    // 就得到 PSO 的真实管线名 —— 这是不修改 Java 也能拿到 PSO label 的办法。
    if (gDebugObjectNames) {
        std::string extraNames;
        for (const ShaderRegUse& e : extraSrvRegs) {
            if (!extraNames.empty()) extraNames += ",";
            extraNames += "t" + std::to_string(e.reg) + "=" + e.name;
        }
        for (const ShaderRegUse& e : extraUavRegs) {
            if (!extraNames.empty()) extraNames += ",";
            extraNames += "u" + std::to_string(e.reg) + "=" + e.name;
        }
        diagLogLine("dx12-device: pipeline=%p ps=%zuB vs=%zuB bindings=%zu srvRanges=%zu "
                    "uavRanges=%zu extraSrv=%zu extraUav=%zu extra=[%s]",
            (void*)pipeline.get(), psBytes.size(), vsBytes.size(),
            desc.bindings.size(), srvRanges.size(), uavRanges.size(),
            extraSrvRegs.size(), extraUavRegs.size(),
            extraNames.empty() ? "none" : extraNames.c_str());
        setDebugNameUtf8(pipeline->rootSignature.Get(),
            "dx12-rootSig pipeline=%p extraSrv=%u extraUav=%u",
            (void*)pipeline.get(), pipeline->extraSrvCount, pipeline->extraUavCount);
    }

    // 记录 per-slot 修正 stride，供 setVertexBuffer 覆盖 Java 传入的错误值。
    for (const auto& ie : inputLayout) {
        int slot = (int)ie.InputSlot;
        if (!pipeline->vertexStrides.count(slot) || correctedStride > pipeline->vertexStrides[slot])
            pipeline->vertexStrides[slot] = correctedStride;
    }

    auto buildPso = [&](DXGI_FORMAT dsvFormat, bool depthEnable,
        D3D12_DEPTH_WRITE_MASK depthWrite, D3D12_COMPARISON_FUNC depthFunc,
        ComPtr<ID3D12PipelineState>& out, std::string& e) -> bool {
        // P19：DX12_DBG_DISABLE_DEPTH=1 时强制关闭深度测试，用于排查黑屏是否由深度配置错误导致。
        static bool forceNoDepth = []() -> bool {
            const char* v = std::getenv("DX12_DBG_DISABLE_DEPTH");
            return v && *v;
        }();
        D3D12_DEPTH_STENCIL_DESC ds{};
        ds.DepthEnable = depthEnable && !forceNoDepth;
        if (forceNoDepth && depthEnable) {
            dbgLog("buildPso: depth test forcibly DISABLED (DX12_DBG_DISABLE_DEPTH=1)");
        }
        ds.DepthWriteMask = depthWrite;
        ds.DepthFunc = depthFunc;
        ds.StencilEnable = FALSE;
        ds.StencilReadMask = D3D12_DEFAULT_STENCIL_READ_MASK;
        ds.StencilWriteMask = D3D12_DEFAULT_STENCIL_WRITE_MASK;

        D3D12_GRAPHICS_PIPELINE_STATE_DESC pso{};
        pso.pRootSignature = rootSig.Get();
        pso.VS.pShaderBytecode = vsBlob->GetBufferPointer();
        pso.VS.BytecodeLength = vsBlob->GetBufferSize();
        pso.PS.pShaderBytecode = psBlob->GetBufferPointer();
        pso.PS.BytecodeLength = psBlob->GetBufferSize();
        pso.InputLayout.NumElements = (UINT)inputLayout.size();
        pso.InputLayout.pInputElementDescs =
            inputLayout.empty() ? nullptr : inputLayout.data();
        pso.BlendState = blend;
        pso.RasterizerState = rs;
        pso.DepthStencilState = ds;
        pso.PrimitiveTopologyType = toTopologyType(desc.topology);
        pso.NumRenderTargets = (UINT)numRT;
        for (int i = 0; i < desc.colorCount; ++i) {
            const PipelineDesc::ColorTarget& ct = desc.colorTargets[i];
            pso.RTVFormats[i] = ct.format < 0 ? DXGI_FORMAT_UNKNOWN
                                              : toDxgiFormat(ct.format);
        }
        pso.DSVFormat = dsvFormat;
        pso.SampleDesc.Count = 1;
        pso.SampleDesc.Quality = 0;
        pso.SampleMask = UINT_MAX;
        // 诊断：打印 PSO 关键字段（一行；HLSL/输入布局这些多行细节只在创建失败时打印，
        // 否则每个管线两次 PSO × 数百个管线会把日志撑到几百 KB）。
        if (gLogLevel >= 2) {
            std::string descInfo =
                "inputElements=" + std::to_string(inputLayout.size()) +
                " numRT=" + std::to_string(numRT) +
                " colorCount=" + std::to_string(desc.colorCount) +
                " topology=" + std::to_string((int)desc.topology) +
                " hasDepth=" + std::to_string(desc.hasDepth) +
                " dsv=" + std::to_string((int)dsvFormat);
            for (int i = 0; i < desc.colorCount; ++i) {
                descInfo += " rt" + std::to_string(i) + "=" + std::to_string((int)pso.RTVFormats[i]);
            }
            dbgLogInfo("createGraphicsPipeline: PSO=[%s]\n", descInfo.c_str());
        }
        HRESULT h = gCtx.device->CreateGraphicsPipelineState(&pso, IID_PPV_ARGS(&out));
        if (FAILED(h)) {
            e = "createGraphicsPipeline: CreateGraphicsPipelineState hr=" + hrText(h);
            dbgLog("createGraphicsPipeline FAILED variant=%s hr=%s numRT=%u dsv=%d "
                   "depthEnable=%d depthFunc=%d",
                dsvFormat == DXGI_FORMAT_UNKNOWN ? "withoutDepth" : "withDepth",
                hrText(h).c_str(), (unsigned)numRT, (int)dsvFormat,
                (int)ds.DepthEnable, (int)ds.DepthFunc);
            // 失败时才转储完整 PSO 描述（这是定位 E_INVALIDARG 的唯一线索）。
            {
                std::string vsStr((const char*)vsBytes.data(), vsBytes.size());
                std::string psStr((const char*)psBytes.data(), psBytes.size());
                int vsLen = std::min((int)vsStr.size(), 400);
                int psLen = std::min((int)psStr.size(), 400);
                dbgLog("createGraphicsPipeline: vs(%zuB)=[%.*s...]\nps(%zuB)=[%.*s...]",
                    vsBytes.size(), vsLen, vsStr.c_str(), psBytes.size(), psLen, psStr.c_str());
            }
            // 详细 PSO 字段诊断（定位 E_INVALIDARG 根因）
            {
                char buf[512];
                snprintf(buf, sizeof(buf),
                    "  pso_fields: rootSig=%p vsPtr=%p vsSize=%u psPtr=%p psSize=%u "
                    "inputElts=%u rtCount=%u dsvFmt=%d topType=%d "
                    "blendIndep=%d depthEnable=%d depthWrite=%d depthFunc=%d",
                    (void*)pso.pRootSignature,
                    (void*)pso.VS.pShaderBytecode, (UINT)pso.VS.BytecodeLength,
                    (void*)pso.PS.pShaderBytecode, (UINT)pso.PS.BytecodeLength,
                    (UINT)pso.InputLayout.NumElements,
                    (UINT)pso.NumRenderTargets, (int)pso.DSVFormat,
                    (int)pso.PrimitiveTopologyType,
                    (int)pso.BlendState.IndependentBlendEnable,
                    (int)pso.DepthStencilState.DepthEnable,
                    (int)pso.DepthStencilState.DepthWriteMask,
                    (int)pso.DepthStencilState.DepthFunc);
                dbgLog(buf);
                for (UINT i = 0; i < pso.InputLayout.NumElements; ++i) {
                    const D3D12_INPUT_ELEMENT_DESC& ie = inputLayout[i];
                    snprintf(buf, sizeof(buf),
                        "  inputEl[%u]: fmt=%d slot=%u offset=%u class=%u step=%u semantic=%s",
                        i, (int)ie.Format, ie.InputSlot, ie.AlignedByteOffset,
                        ie.InputSlotClass, ie.InstanceDataStepRate,
                        ie.SemanticName);
                    dbgLog(buf);
                }
                for (int i = 0; i < desc.colorCount; ++i) {
                    dbgLog("  rt[%d]: fmt=%d blend=%d writeMask=0x%02x",
                        i, (int)pso.RTVFormats[i],
                        (int)pso.BlendState.RenderTarget[i].BlendEnable,
                        (unsigned)pso.BlendState.RenderTarget[i].RenderTargetWriteMask);
                }
            }
            dbgLog("  === PSO field probe (D3D12 debug layer unavailable -> bisect) ===");
            if (gLogLevel >= 2) {
                // 本机没有安装 D3D12 SDK 调试层（d3d12SDKLayers.dll 缺失），InfoQueue 永远是空的。
                // 因此逐个把可疑字段改回「一定合法」的取值重试，找出让 CreateGraphicsPipelineState
                // 返回 E_INVALIDARG 的那一个。只在创建失败时执行，不影响正常路径。
                auto tryVariant = [&](const char* label, D3D12_GRAPHICS_PIPELINE_STATE_DESC d) {
                    ComPtr<ID3D12PipelineState> probe;
                    const HRESULT hr2 = gCtx.device->CreateGraphicsPipelineState(
                        &d, IID_PPV_ARGS(&probe));
                    dbgLog("  probe %-18s -> %s", label, SUCCEEDED(hr2) ? "OK" : "fail");
                };
                { auto d = pso; d.DSVFormat = DXGI_FORMAT_UNKNOWN;
                  d.DepthStencilState.DepthEnable = FALSE;
                  d.DepthStencilState.DepthWriteMask = D3D12_DEPTH_WRITE_MASK_ZERO;
                  tryVariant("dsv=unknown", d); }
                { auto d = pso; d.NumRenderTargets = 0; tryVariant("numRT=0", d); }
                { auto d = pso;
                  for (UINT k = 0; k < 8; ++k) d.RTVFormats[k] = DXGI_FORMAT_UNKNOWN;
                  d.NumRenderTargets = 1; d.RTVFormats[0] = DXGI_FORMAT_R8G8B8A8_UNORM;
                  tryVariant("rtv=rgba8", d); }
                { auto d = pso; d.DepthStencilState.DepthWriteMask = D3D12_DEPTH_WRITE_MASK_ZERO;
                  tryVariant("depthWrite=zero", d); }
                { auto d = pso; d.DepthStencilState.DepthFunc = D3D12_COMPARISON_FUNC_ALWAYS;
                  tryVariant("depthFunc=always", d); }
                { auto d = pso; d.RasterizerState.CullMode = D3D12_CULL_MODE_NONE;
                  tryVariant("cull=none", d); }
                { auto d = pso; d.SampleDesc.Count = 1; d.SampleDesc.Quality = 0;
                  d.SampleMask = UINT_MAX; tryVariant("sample=default", d); }
                { auto d = pso; d.InputLayout.NumElements = 0;
                  d.InputLayout.pInputElementDescs = nullptr; tryVariant("no-inputlayout", d); }
                { auto d = pso; d.PS.pShaderBytecode = nullptr; d.PS.BytecodeLength = 0;
                  tryVariant("no-ps", d); }
                { auto d = pso; d.VS.pShaderBytecode = nullptr; d.VS.BytecodeLength = 0;
                  tryVariant("no-vs", d); }
                // PS 是唯一被拒的字段：检查它到底是什么字节码，并试一次 ps_5_0 重编译。
                {
                    char magic[5] = {};
                    const size_t msz = std::min<size_t>(4, psBlob->GetBufferSize());
                    std::memcpy(magic, psBlob->GetBufferPointer(), msz);
                    ComPtr<ID3D11ShaderReflection> refl;
                    const HRESULT rhr = D3DReflect(psBlob->GetBufferPointer(),
                        psBlob->GetBufferSize(), IID_ID3D11ShaderReflection,
                        reinterpret_cast<void**>(refl.GetAddressOf()));
                    if (SUCCEEDED(rhr) && refl) {
                        D3D11_SHADER_DESC sd{};
                        refl->GetDesc(&sd);
                        dbgLog("  PS blob: magic='%s' %zuB version=0x%x type=%d in=%u out=%u",
                            magic, psBlob->GetBufferSize(), sd.Version, (int)sd.Version >> 16,
                            sd.InputParameters, sd.OutputParameters);
                    } else {
                        dbgLog("  PS blob: magic='%s' %zuB D3DReflect FAILED hr=%s",
                            magic, psBlob->GetBufferSize(), hrText(rhr).c_str());
                    }
                    ComPtr<ID3DBlob> ps50;
                    std::string e50;
                    if (compileShaderBytecode(psBytes, "fragment", "ps_5_0", ps50, e50)) {
                        D3D12_GRAPHICS_PIPELINE_STATE_DESC d = pso;
                        d.PS.pShaderBytecode = ps50->GetBufferPointer();
                        d.PS.BytecodeLength = ps50->GetBufferSize();
                        tryVariant("ps_5_0", d);
                    } else {
                        dbgLog("  PS ps_5_0 recompile failed: %s", e50.c_str());
                    }
                    // 打印 VS 输出 / PS 输入签名：D3D12 在两者不匹配时同样返回 E_INVALIDARG。
                    auto dumpSig = [&](const char* tag, ID3DBlob* blob) {
                        ComPtr<ID3D11ShaderReflection> rf;
                        if (FAILED(D3DReflect(blob->GetBufferPointer(), blob->GetBufferSize(),
                                IID_ID3D11ShaderReflection,
                                reinterpret_cast<void**>(rf.GetAddressOf()))) || !rf) {
                            dbgLog("  sig %s: reflect failed", tag);
                            return;
                        }
                        D3D11_SHADER_DESC sd{};
                        rf->GetDesc(&sd);
                        for (UINT k = 0; k < sd.OutputParameters; ++k) {
                            D3D11_SIGNATURE_PARAMETER_DESC p{};
                            if (FAILED(rf->GetOutputParameterDesc(k, &p))) continue;
                            dbgLog("  sig %s out[%u] %s%u rt/reg=%u comp=%u mask=0x%x",
                                tag, k, p.SemanticName, p.SemanticIndex, p.Register,
                                (unsigned)p.ComponentType, (unsigned)p.Mask);
                        }
                        for (UINT k = 0; k < sd.InputParameters; ++k) {
                            D3D11_SIGNATURE_PARAMETER_DESC p{};
                            if (FAILED(rf->GetInputParameterDesc(k, &p))) continue;
                            dbgLog("  sig %s in[%u] %s%u reg=%u comp=%u mask=0x%x",
                                tag, k, p.SemanticName, p.SemanticIndex, p.Register,
                                (unsigned)p.ComponentType, (unsigned)p.Mask);
                        }
                    };
                    dumpSig("vs", vsBlob.Get());
                    dumpSig("ps", psBlob.Get());
                    dbgLog("  full ps HLSL:\n%.*s", (int)psBytes.size(),
                        (const char*)psBytes.data());
                }
            }
            dbgLog("  === D3D12 validation messages ===");
            if (gCtx.infoQueue) {
                UINT64 count = gCtx.infoQueue->GetNumStoredMessages();
                dbgLog("  InfoQueue stored=%llu", (unsigned long long)count);
                UINT64 start = count > 64 ? count - 64 : 0;
                for (UINT64 i = start; i < count; ++i) {
                    SIZE_T len = 0;
                    if (FAILED(gCtx.infoQueue->GetMessage((UINT)i, nullptr, &len))) continue;
                    std::vector<char> buf(len > 0 ? len : 1);
                    D3D12_MESSAGE* msg = reinterpret_cast<D3D12_MESSAGE*>(buf.data());
                    if (SUCCEEDED(gCtx.infoQueue->GetMessage((UINT)i, msg, &len))) {
                        const char* sev = "?";
                        switch (msg->Severity) {
                            case D3D12_MESSAGE_SEVERITY_CORRUPTION: sev = "CORRUPTION"; break;
                            case D3D12_MESSAGE_SEVERITY_ERROR: sev = "ERROR"; break;
                            case D3D12_MESSAGE_SEVERITY_WARNING: sev = "WARNING"; break;
                            default: break;
                        }
                        dbgLog("  InfoQueue[%s] %s", sev, msg->pDescription ? msg->pDescription : "");
                    }
                }
            }
            return false;
        }
        return true;
    };

    D3D12_DEPTH_WRITE_MASK depthWrite = (desc.hasDepth && desc.depthWrite)
        ? D3D12_DEPTH_WRITE_MASK_ALL : D3D12_DEPTH_WRITE_MASK_ZERO;
    D3D12_COMPARISON_FUNC depthFunc = desc.hasDepth
        ? toD3d12Compare((uint8_t)desc.depthCompareOp) : D3D12_COMPARISON_FUNC_ALWAYS;

    // 始终同时创建两个 PSO：withDepth（DSV=D32_FLOAT）和
    // withoutDepth（DSV=UNKNOWN，depthEnable=false），以支持运行时 hasDepth 与
    // 编译时 desc.hasDepth 不一致的场景（如 pipeline/gui 编译时无深度，但渲染
    // pass 请求 hasDepth=true）。
    // 关键：withDepth 的 depthEnable/depthFunc 必须跟随 desc.hasDepth，
    // 否则无深度管线（如 GUI）会被强制开启深度测试并拿到无效 depthFunc（如 8）→ 全黑。
    bool wDepthEnable = desc.hasDepth;
    D3D12_COMPARISON_FUNC wDepthFunc = desc.hasDepth
        ? toD3d12Compare((uint8_t)desc.depthCompareOp) : D3D12_COMPARISON_FUNC_ALWAYS;
    if (!buildPso(DXGI_FORMAT_D32_FLOAT, wDepthEnable, depthWrite, wDepthFunc,
        pipeline->withDepth, err)) {
        return nullptr;
    }
    // 690 fix 的策略跳过：只需一个 PSO 变体就能证明 root signature 与着色器匹配
    // （690 是 PS/VS 的静态检查，与深度变体无关）。而且这里必须**只建 withDepth**：
    // 这些管线的 PS 写 gl_FragDepth，再建 DSV=UNKNOWN 的 withoutDepth 变体会让调试层
    // 新报 WARNING 680（"pixel shader expects a Depth Stencil View, but none will be
    // bound"）——那等于用一个新消息换掉 690。见 finishGraphicsPipeline 的说明。
    if (pipeline->extraSrvCount || pipeline->extraUavCount) {
        return finishGraphicsPipeline(pipeline);
    }
    if (numRT == 0) {
        // 26.4 的 oit_depth_bounds_cull 只有深度附件（numRT==0），我们的
        // Java 前端又给它取了 unused 颜色槽。withoutDepth 变体此时会是
        // "无 RTV + DSV=UNKNOWN" 的 PSO —— D3D12 明确拒绝这种组合
        // （CreateGraphicsPipelineState 返回 E_INVALIDARG），而这个变体在运行时
        // 也不可能被用（没有颜色附件又没有深度附件的 pass 不存在）。
        // 直接复用 withDepth，既保留 setPipeline 的兜底，也不再制造无效 PSO。
        pipeline->withoutDepth = pipeline->withDepth;
        return finishGraphicsPipeline(pipeline);
    }
    if (!buildPso(DXGI_FORMAT_UNKNOWN, false, D3D12_DEPTH_WRITE_MASK_ZERO,
        D3D12_COMPARISON_FUNC_ALWAYS, pipeline->withoutDepth, err)) {
        return nullptr;
    }
    return finishGraphicsPipeline(pipeline);
}

void destroyPipeline(Dx12Pipeline* pipeline) {
    DBG_LOG_DEBUG("destroyPipeline: pso=%p", (void*)pipeline);
    delete pipeline;
    DBG_LOG_DEBUG("destroyPipeline: done");
}

// ---------------------------------------------------------------------------
// P69: compute 管线（LOD 网格 GPU 生成）
//
// 根签名：b0 = 32bit root constants（可选）+ 单个描述符表（SRV t0.. 然后 UAV u0..）。
// 描述符堆按命令列表在飞槽位（3 段 ring）划分，dispatch 只覆写自己那段。
// ---------------------------------------------------------------------------
namespace {
constexpr UINT kComputeRing = 3;
}

Dx12ComputePipeline* createComputePipeline(const void* csSource, int csLen,
    int srvCount, int uavCount, int constCount, std::string& err) {
    if (!ensureDevice(err)) return nullptr;
    if (!csSource || csLen <= 0) { err = "createComputePipeline: empty source"; return nullptr; }
    if (srvCount < 0 || uavCount < 0 || srvCount + uavCount > 60) {
        err = "createComputePipeline: bad binding counts"; return nullptr;
    }
    if (constCount < 0) constCount = 0;
    if (constCount > 64) { err = "createComputePipeline: constCount > 64"; return nullptr; }

    std::vector<uint8_t> src((const uint8_t*)csSource,
        (const uint8_t*)csSource + (size_t)csLen);
    ComPtr<ID3DBlob> csBlob;
    if (!compileShaderBytecode(src, "compute", "cs_5_1", csBlob, err)) return nullptr;

    std::vector<D3D12_DESCRIPTOR_RANGE> ranges;
    ranges.reserve(2);
    if (srvCount > 0) {
        D3D12_DESCRIPTOR_RANGE r{};
        r.RangeType = D3D12_DESCRIPTOR_RANGE_TYPE_SRV;
        r.NumDescriptors = (UINT)srvCount;
        r.BaseShaderRegister = 0;
        r.RegisterSpace = 0;
        r.OffsetInDescriptorsFromTableStart = 0;
        ranges.push_back(r);
    }
    if (uavCount > 0) {
        D3D12_DESCRIPTOR_RANGE r{};
        r.RangeType = D3D12_DESCRIPTOR_RANGE_TYPE_UAV;
        r.NumDescriptors = (UINT)uavCount;
        r.BaseShaderRegister = 0;
        r.RegisterSpace = 0;
        r.OffsetInDescriptorsFromTableStart = (UINT)srvCount;
        ranges.push_back(r);
    }

    std::vector<D3D12_ROOT_PARAMETER> params;
    params.reserve(2);
    if (constCount > 0) {
        // 必须最先填 b0，索引固定为 0（dispatchCompute 依赖该顺序）。
        D3D12_ROOT_PARAMETER p{};
        p.ParameterType = D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS;
        p.Constants.ShaderRegister = 0;
        p.Constants.RegisterSpace = 0;
        p.Constants.Num32BitValues = (UINT)constCount;
        p.ShaderVisibility = D3D12_SHADER_VISIBILITY_ALL;
        params.push_back(p);
    }
    if (!ranges.empty()) {
        D3D12_ROOT_PARAMETER p{};
        p.ParameterType = D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE;
        p.DescriptorTable.NumDescriptorRanges = (UINT)ranges.size();
        p.DescriptorTable.pDescriptorRanges = ranges.data();
        p.ShaderVisibility = D3D12_SHADER_VISIBILITY_ALL;
        params.push_back(p);
    }

    D3D12_ROOT_SIGNATURE_DESC rsDesc{};
    rsDesc.NumParameters = (UINT)params.size();
    rsDesc.pParameters = params.empty() ? nullptr : params.data();
    rsDesc.NumStaticSamplers = 0;
    rsDesc.pStaticSamplers = nullptr;
    rsDesc.Flags = D3D12_ROOT_SIGNATURE_FLAG_NONE;

    ComPtr<ID3DBlob> rsBlob, rsErr;
    HRESULT hr = D3D12SerializeRootSignature(&rsDesc, D3D_ROOT_SIGNATURE_VERSION_1_0,
        &rsBlob, &rsErr);
    if (FAILED(hr)) {
        err = "createComputePipeline: D3D12SerializeRootSignature hr=0x" + hrText(hr);
        return nullptr;
    }
    ComPtr<ID3D12RootSignature> rootSig;
    hr = gCtx.device->CreateRootSignature(0, rsBlob->GetBufferPointer(),
        rsBlob->GetBufferSize(), IID_PPV_ARGS(&rootSig));
    if (FAILED(hr)) {
        err = "createComputePipeline: CreateRootSignature hr=0x" + hrText(hr);
        return nullptr;
    }

    D3D12_COMPUTE_PIPELINE_STATE_DESC psoDesc{};
    psoDesc.pRootSignature = rootSig.Get();
    psoDesc.CS = { csBlob->GetBufferPointer(), csBlob->GetBufferSize() };
    psoDesc.NodeMask = 0;
    psoDesc.Flags = D3D12_PIPELINE_STATE_FLAG_NONE;
    ComPtr<ID3D12PipelineState> pso;
    hr = gCtx.device->CreateComputePipelineState(&psoDesc, IID_PPV_ARGS(&pso));
    if (FAILED(hr)) {
        err = "createComputePipeline: CreateComputePipelineState hr=0x" + hrText(hr);
        return nullptr;
    }

    auto pipeline = std::make_unique<Dx12ComputePipeline>();
    pipeline->rootSig = rootSig;
    pipeline->pso = pso;
    pipeline->srvCount = srvCount;
    pipeline->uavCount = uavCount;
    pipeline->constCount = constCount;
    pipeline->inc = gCtx.device->GetDescriptorHandleIncrementSize(
        D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);

    const UINT perSlot = (UINT)(srvCount + uavCount);
    if (perSlot > 0) {
        D3D12_DESCRIPTOR_HEAP_DESC hd{};
        hd.Type = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        hd.NumDescriptors = perSlot * kComputeRing;
        hd.Flags = D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE;
        hr = gCtx.device->CreateDescriptorHeap(&hd, IID_PPV_ARGS(&pipeline->heap));
        if (FAILED(hr)) {
            err = "createComputePipeline: CreateDescriptorHeap hr=0x" + hrText(hr);
            return nullptr;
        }
    }
    dbgLogInfo("createComputePipeline: srv=%d uav=%d consts=%d pso=%p",
        srvCount, uavCount, constCount, (void*)pipeline->pso.Get());
    return pipeline.release();
}

void destroyComputePipeline(Dx12ComputePipeline* pipeline) {
    DBG_LOG_DEBUG("destroyComputePipeline: pso=%p", (void*)pipeline);
    delete pipeline;
}

bool dispatchCompute(CommandContext* ctx, Dx12ComputePipeline* pipeline,
    const int* constants, int constCount, const ComputeBinding* srvs, int srvCount,
    const ComputeBinding* uavs, int uavCount, int groupX, int groupY, int groupZ,
    std::string& err) {
    if (!ctx || !ctx->listOpen) { err = "dispatchCompute: no open command list"; return false; }
    if (!pipeline || !pipeline->pso || !pipeline->rootSig) {
        err = "dispatchCompute: invalid pipeline"; return false;
    }
    if (srvCount != pipeline->srvCount || uavCount != pipeline->uavCount) {
        err = "dispatchCompute: binding count mismatch"; return false;
    }
    if (constCount < 0) constCount = 0;
    if (constCount > pipeline->constCount) constCount = pipeline->constCount;
    if (constCount > 0 && !constants) {
        err = "dispatchCompute: null constants"; return false;
    }
    const UINT perSlot = (UINT)(pipeline->srvCount + pipeline->uavCount);
    if (perSlot == 0 || !pipeline->heap) {
        err = "dispatchCompute: pipeline has no bindings"; return false;
    }

    const UINT slot = ctx->currentListSlot % kComputeRing;
    const UINT baseIndex = slot * perSlot;
    D3D12_CPU_DESCRIPTOR_HANDLE cpu =
        pipeline->heap->GetCPUDescriptorHandleForHeapStart();
    cpu.ptr += (SIZE_T)baseIndex * pipeline->inc;
    D3D12_GPU_DESCRIPTOR_HANDLE gpu =
        pipeline->heap->GetGPUDescriptorHandleForHeapStart();
    gpu.ptr += (UINT64)baseIndex * pipeline->inc;

    // 写本槽位描述符：先 SRV（t0..），再 UAV（u0..）。
    for (int i = 0; i < srvCount; ++i) {
        const ComputeBinding& b = srvs[i];
        if (!b.buffer || !b.buffer->resource || b.count <= 0 || b.stride <= 0) {
            err = "dispatchCompute: invalid srv binding"; return false;
        }
        // S3：过渡判定集中在 transitionBufferTo（UPLOAD/READBACK 堆不可过渡）。
        // 这里不再自己写 if (heapType == DEFAULT)——UAV 循环就是因为漏掉这个判断
        // 而对 MAP_WRITE staging buffer 发了非法 barrier；两半现在走同一条规则。
        transitionBufferTo(ctx, b.buffer, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
        D3D12_SHADER_RESOURCE_VIEW_DESC sd{};
        sd.Format = DXGI_FORMAT_UNKNOWN;
        sd.ViewDimension = D3D12_SRV_DIMENSION_BUFFER;
        sd.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
        sd.Buffer.FirstElement = (UINT64)b.offset;
        sd.Buffer.NumElements = (UINT)b.count;
        sd.Buffer.StructureByteStride = (UINT)b.stride;
        sd.Buffer.Flags = D3D12_BUFFER_SRV_FLAG_NONE;
        D3D12_CPU_DESCRIPTOR_HANDLE dst = cpu;
        dst.ptr += (SIZE_T)i * pipeline->inc;
        gCtx.device->CreateShaderResourceView(b.buffer->resource.Get(), &sd, dst);
    }
    for (int i = 0; i < uavCount; ++i) {
        const ComputeBinding& b = uavs[i];
        if (!b.buffer || !b.buffer->resource || b.count <= 0 || b.stride <= 0) {
            err = "dispatchCompute: invalid uav binding"; return false;
        }
        transitionBufferTo(ctx, b.buffer, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        D3D12_UNORDERED_ACCESS_VIEW_DESC ud{};
        ud.Format = DXGI_FORMAT_UNKNOWN;
        ud.ViewDimension = D3D12_UAV_DIMENSION_BUFFER;
        ud.Buffer.FirstElement = (UINT64)b.offset;
        ud.Buffer.NumElements = (UINT)b.count;
        ud.Buffer.StructureByteStride = (UINT)b.stride;
        ud.Buffer.CounterOffsetInBytes = 0;
        ud.Buffer.Flags = D3D12_BUFFER_UAV_FLAG_NONE;
        D3D12_CPU_DESCRIPTOR_HANDLE dst = cpu;
        dst.ptr += (SIZE_T)(srvCount + i) * pipeline->inc;
        gCtx.device->CreateUnorderedAccessView(b.buffer->resource.Get(), nullptr, &ud, dst);
    }

    ID3D12DescriptorHeap* heaps[] = { pipeline->heap.Get() };
    ctx->commandList->SetDescriptorHeaps(1, heaps);
    ctx->commandList->SetComputeRootSignature(pipeline->rootSig.Get());
    ctx->commandList->SetPipelineState(pipeline->pso.Get());
    if (pipeline->constCount > 0) {
        ctx->commandList->SetComputeRoot32BitConstants(0, (UINT)constCount,
            constants, 0);
    }
    ctx->commandList->SetComputeRootDescriptorTable(
        pipeline->constCount > 0 ? 1 : 0, gpu);
    ctx->commandList->Dispatch(
        (UINT)std::max(0, groupX), (UINT)std::max(0, groupY), (UINT)std::max(0, groupZ));

    // UAV 写完之后立刻可能被当作顶点/索引缓冲读取（同一个命令列表内），
    // 显式插 UAV barrier 保证写入对后续读取可见。
    for (int i = 0; i < uavCount; ++i) {
        if (!uavs[i].buffer || !uavs[i].buffer->resource) continue;
        D3D12_RESOURCE_BARRIER ub{};
        ub.Type = D3D12_RESOURCE_BARRIER_TYPE_UAV;
        ub.UAV.pResource = uavs[i].buffer->resource.Get();
        ctx->commandList->ResourceBarrier(1, &ub);
    }

    // 恢复图形描述符堆并作废 setPipeline 快速路径缓存（根签名已换成 compute 的）。
    if (gCtx.drawHeap) {
        ID3D12DescriptorHeap* drawHeaps[] = { gCtx.drawHeap.Get() };
        ctx->commandList->SetDescriptorHeaps(1, drawHeaps);
    }
    ctx->cachedPso = nullptr;
    ctx->currentPipeline = nullptr;
    return true;
}

// ---------------------------------------------------------------------------
// P6: draw 命令录制（渲染 pass 内）
// ---------------------------------------------------------------------------

// 外部（AMD ffx-api）dispatch 之后的统一状态恢复点。见 dx12_device.h 的说明：
// 之前这段逻辑在 fsr4_upscale / fsr_ray_regeneration / rt_hand_denoise /
// ngx_dlss_render 里各抄了一份，而 amd_fg 的 PrepareV2 调用点漏掉了它 ——
// 集中到一处后，新增 ffx 调用点只需调用本函数，不会再出现"第四个半拷贝"。
void rebindOwnDrawState(CommandContext* ctx) {
    if (!ctx) return;
    if (gCtx.drawHeap && ctx->commandList) {
        ID3D12DescriptorHeap* heaps[] = { gCtx.drawHeap.Get() };
        ctx->commandList->SetDescriptorHeaps(1, heaps);
    }
    // PSO 快速路径以 (PSO) 为键，根签名不在键里；外部 dispatch 换过根签名后
    // 必须作废缓存，否则同一个 PSO 的再次绑定会被错误地跳过。
    ctx->cachedPso = nullptr;
    ctx->currentPipeline = nullptr;
}

bool setPipeline(CommandContext* ctx, Dx12Pipeline* pipeline, bool hasDepth, std::string& err) {
    if (!ctx || !ctx->listOpen) { err = "setPipeline: no open command list"; return false; }
    if (!pipeline) { err = "setPipeline: null pipeline"; return false; }
    ID3D12PipelineState* pso = hasDepth ? pipeline->withDepth.Get() : pipeline->withoutDepth.Get();
    if (!pso) pso = pipeline->withDepth.Get();  // 无深度渲染但管线未建 withoutDepth 时回退
    if (!pipeline->rootSignature) { err = "setPipeline: null root signature"; return false; }
    // P64：快速路径——同一命令列表内重复设置同一 PSO 时，root signature / PSO /
    // topology 三者均未变，跳过 3 次驱动调用（GUI/串行路径同一管线连续 draw 常见）。
    // 比较 PSO 裸指针：管线被销毁重建会得到新的 ID3D12PipelineState，不会误命中。
    if (pso == ctx->cachedPso) {
        ctx->currentPipeline = pipeline;  // 保持 setVertexBuffer 的 stride 修正
        return true;
    }
    // P6 崩溃修复（第 5 轮）：D3D12 规定使用任何 root 参数（SetGraphicsRootDescriptorTable
    // 等）前必须先 SetGraphicsRootSignature。此前缺失 → UMD 首次真实 draw 时对 NULL root
    // signature 解引用崩溃（hs_err：NVIDIA UMD 内读 NULL+0x2b88，AV，PC 0x7ffcd70e8fa3）。
    ctx->commandList->SetGraphicsRootSignature(pipeline->rootSignature.Get());
    ctx->commandList->SetPipelineState(pso);
    ctx->currentPipeline = pipeline;
    ctx->cachedPso = pso;
    // P6 纯色黑屏修复：D3D12 命令列表初始 topology 是 UNDEFINED，必须显式
    // IASetPrimitiveTopology，否则 GPU 丢弃全部图元（只有 clear 色可见）。
    D3D12_PRIMITIVE_TOPOLOGY topo = toPrimitiveTopology(pipeline->topology);
    ctx->commandList->IASetPrimitiveTopology(topo);
    // P27：setPipeline 每 draw 调用一次（可上万次/帧），降级为 DEBUG 日志。
    DBG_LOG_DEBUG("setPipeline rootSig=%p pso=%p hasDepth=%d topoOrdinal=%d topo=%d",
        (void*)pipeline->rootSignature.Get(), (void*)pso, (int)hasDepth,
        (int)pipeline->topology, (int)topo);
    return true;
}

bool setScissor(CommandContext* ctx, int x, int y, int w, int h, std::string& err) {
    if (!ctx || !ctx->listOpen) { err = "setScissor: no open command list"; return false; }
    D3D12_RECT rect{ (LONG)x, (LONG)y, (LONG)x + w, (LONG)y + h };
    ctx->commandList->RSSetScissorRects(1, &rect);
    return true;
}

bool setVertexBuffer(CommandContext* ctx, int slot, Dx12Object* buffer, long long offset, int stride, std::string& err) {
    if (!ctx || !ctx->listOpen) { err = "setVertexBuffer: no open command list"; return false; }
    if (slot < 0 || slot >= 16) { err = "setVertexBuffer: slot out of range"; return false; }
    if (!buffer || buffer->kind != Dx12Object::Kind::Buffer) {
        err = "setVertexBuffer: invalid buffer handle"; return false;
    }
    if (offset < 0 || offset >= buffer->size) { err = "setVertexBuffer: offset out of bounds"; return false; }
    transitionBufferTo(ctx, buffer, D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER);
    // P6：使用管线中记录的修正 stride（覆盖 Java 传入的错误值）
    UINT effectiveStride = (UINT)stride;
    if (ctx->currentPipeline && ctx->currentPipeline->vertexStrides.count(slot))
        effectiveStride = ctx->currentPipeline->vertexStrides[slot];
    D3D12_VERTEX_BUFFER_VIEW vb{};
    vb.BufferLocation = buffer->resource->GetGPUVirtualAddress() + (UINT64)offset;
    vb.SizeInBytes = (UINT)(buffer->size - offset);
    vb.StrideInBytes = effectiveStride;
    ctx->commandList->IASetVertexBuffers((UINT)slot, 1, &vb);
    // P6 诊断：确认每帧 draw 前确实绑定了顶点缓冲（内容尺寸/stride）。
    DBG_LOG_DEBUG("setVertexBuffer: slot=%d buf=%p size=%lld off=%lld javaStride=%d effStride=%d heap=%d",
        slot, (void*)buffer, (long long)buffer->size, (long long)offset,
        (int)stride, (int)effectiveStride, (int)buffer->heapType);
#ifdef DIAG_READBACK_COLOR_TEX
    // P20 诊断：每次 drawIndexed 立即读回顶点前 16 floats，不依赖频率计数。
    // 与 beginRenderPass color target 日志配合，确认顶点数据非零。
    {
        static bool vb_done = false;
        if (!vb_done) {
            vb_done = true;
            dbgLog("setVB[diag]: reading vertex buffer first 16 floats (%lld bytes)",
                (long long)std::min<long long>(buffer->size - offset, 128));
            dbgReadbackBufferBytes(buffer, offset < 0 ? 0 : offset, 128, "vb_once");
        }
    }
#endif
    return true;
}

bool setIndexBuffer(CommandContext* ctx, Dx12Object* buffer, int indexType, std::string& err) {
    if (!ctx || !ctx->listOpen) { err = "setIndexBuffer: no open command list"; return false; }
    if (!buffer || buffer->kind != Dx12Object::Kind::Buffer) {
        err = "setIndexBuffer: invalid buffer handle"; return false;
    }
    transitionBufferTo(ctx, buffer, D3D12_RESOURCE_STATE_INDEX_BUFFER);
    D3D12_INDEX_BUFFER_VIEW ib{};
    ib.BufferLocation = buffer->resource->GetGPUVirtualAddress();
    ib.SizeInBytes = (UINT)buffer->size;
    ib.Format = indexType == 1 ? DXGI_FORMAT_R32_UINT : DXGI_FORMAT_R16_UINT;
    ctx->commandList->IASetIndexBuffer(&ib);
    // P6 诊断：确认每帧 draw 前确实绑定了索引缓冲（内容尺寸/索引宽度）。
    DBG_LOG_DEBUG("setIndexBuffer: buf=%p size=%lld idxWidth=%d heap=%d",
        (void*)buffer, (long long)buffer->size, indexType == 1 ? 4 : 2,
        (int)buffer->heapType);
    return true;
}

bool pushDescriptors(CommandContext* ctx, const std::vector<DrawBinding>& bindings, std::string& err) {
    if (!ctx || !ctx->listOpen) { err = "pushDescriptors: no open command list"; return false; }
    UINT count = (UINT)bindings.size();
    // B：CBV 走 root descriptor（不占堆槽位），SRV / UAV 都需要写瞬时描述符堆。
    UINT cbvCount = 0;
    UINT srvCount = 0;
    UINT uavCount = 0;
    for (const DrawBinding& b : bindings) {
        if (b.type == 0) {
            ++cbvCount;
        } else if (b.type == 5) {
            ++uavCount;
        } else {
            ++srvCount;
        }
    }
    // ERROR 690 fix（与 createGraphicsPipeline 的 DXBC 反射成对）：root signature 的
    // SRV/UAV 表尾部为"着色器静态使用、Java 绑定表没有"的寄存器追加了
    // Dx12Pipeline::extraSrvCount/extraUavCount 个 1-descriptor range。这里必须在
    // 每次 push 时也写这些槽位（NULL 描述符），顺序与 range 追加顺序一致；否则表尾
    // 指向别的 draw 残留/未初始化描述符 —— 那比原来的 690 警告更糟（这正是
    // docs/DX12-DEBUG-LAYER-TRIAGE.md §F2 警告过的坑）。
    const UINT extraSrv = ctx->currentPipeline ? ctx->currentPipeline->extraSrvCount : 0;
    const UINT extraUav = ctx->currentPipeline ? ctx->currentPipeline->extraUavCount : 0;
    const UINT totalSrv = srvCount + extraSrv;
    const UINT totalUav = uavCount + extraUav;
    if (count == 0 && totalSrv == 0 && totalUav == 0) return true;
    if (ctx->nextDrawSlot + totalSrv + totalUav > syncRingCapacity()) {
        // 诊断：带上槽位画像，便于定位是哪条路径的 burst 超限（图集上传等）。
        err = "pushDescriptors: draw descriptor heap exhausted for this frame (next="
            + std::to_string((long long)ctx->nextDrawSlot)
            + " need=" + std::to_string((long long)(totalSrv + totalUav))
            + " cap=" + std::to_string((long long)syncRingCapacity())
            + " section=" + std::to_string((long long)kDrawHeapPerFrame)
            + " fence=" + std::to_string((long long)ctx->fenceValue) + ")";
        return false;
    }
    // P16 诊断：每帧首 pushDescriptors 打印 binding 数量（确认 uniform/texture 被推送）
    static int pdFrameCount = 0;
    if ((int)ctx->fenceValue != pdFrameCount) {
        pdFrameCount = (int)ctx->fenceValue;
        dbgLogDebug("pushDescriptors[%llu]: count=%u firstBuf=%p firstView=%p",
            (unsigned long long)ctx->fenceValue, count,
            (void*)(count > 0 ? (void*)bindings[0].buffer : nullptr),
            (void*)(count > 0 ? (void*)bindings[0].view : nullptr));
        // P21 诊断：打印每个 binding 的 buffer/offset，定位 UBO shader 读取偏移
        for (UINT j = 0; j < count && j < 8; ++j) {
            const DrawBinding& bj = bindings[j];
            const char* tname = bj.type == 0 ? "CBV" : bj.type == 1 ? "SRV" : bj.type == 2 ? "BUF" : "?";
            dbgLogDebug("pushDesc BIND[%u]: type=%s buf=%p off=%lld len=%lld view=%p heap=%d",
                (unsigned)j, tname,
                (void*)(bj.buffer ? bj.buffer : nullptr),
                (long long)bj.offset, (long long)bj.length,
                (void*)(bj.view ? bj.view : nullptr),
                (int)(bj.buffer ? bj.buffer->heapType : -1));
        }
    }
    SIZE_T base = (SIZE_T)(ctx->drawHeapSlotBase + ctx->nextDrawSlot) * gCtx.drawInc;
    D3D12_CPU_DESCRIPTOR_HANDLE cpu = gCtx.drawHeap->GetCPUDescriptorHandleForHeapStart();
    cpu.ptr += base;
    // 稠密编号：cbvIdx -> root 参数索引；srvIdx -> SRV 堆槽 / SRV 表内序号；
    // uavIdx -> UAV 堆槽（紧跟在 SRV 槽之后）/ UAV 表内序号。
    UINT cbvIdx = 0;
    UINT srvIdx = 0;
    UINT uavIdx = 0;
    for (UINT i = 0; i < count; ++i) {
        const DrawBinding& b = bindings[i];
        DBG_LOG_DEBUG("pushDesc[%u] type=%d buf=%p view=%p off=%lld len=%lld texel=%d",
            (unsigned)i, (int)b.type, (void*)b.buffer, (void*)b.view,
            (long long)b.offset, (long long)b.length, b.texelFormat);
        switch (b.type) {
            case 0: {  // CBV -> root descriptor（地址烘焙进命令列表，不写描述符堆）
                if (!b.buffer || b.buffer->kind != Dx12Object::Kind::Buffer || !b.buffer->resource) {
                    dbgLog("pushDesc[%u] INVALID CBV buffer", (unsigned)i);
                    err = "pushDescriptors: invalid buffer for CBV entry " + std::to_string(i);
                    return false;
                }
                transitionBufferTo(ctx, b.buffer, D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER);
                D3D12_GPU_VIRTUAL_ADDRESS va =
                    b.buffer->resource->GetGPUVirtualAddress() + (UINT64)b.offset;
                // P20：诊断 CBV 地址（每帧首 pushDescriptors 打印）
                static UINT64 lastPdFrame = 0;
                if ((UINT64)ctx->fenceValue != lastPdFrame) {
                    lastPdFrame = (UINT64)ctx->fenceValue;
                    dbgLogDebug("pushDesc CBV[%u]: bufGVA=%llx off=%lld rootVA=%llx heap=%d",
                        (unsigned)i,
                        (unsigned long long)b.buffer->resource->GetGPUVirtualAddress(),
                        (long long)b.offset,
                        (unsigned long long)va,
                        (int)b.buffer->heapType);
                    // P21：额外诊断 binding[1]（DynamicTransforms UBO）的 offset，确认 shader 读取位置
                    if (i == 0 && count > 1) {
                        const DrawBinding& b1 = bindings[1];
                        dbgLogDebug("pushDesc UBO_BIND[1]: bufGVA=%llx off=%lld len=%lld heap=%d",
                            (unsigned long long)b1.buffer ? (unsigned long long)b1.buffer->resource->GetGPUVirtualAddress() : 0ULL,
                            (long long)b1.offset, (long long)b1.length,
                            (int)(b1.buffer ? b1.buffer->heapType : -1));
                    }
                }
                ctx->commandList->SetGraphicsRootConstantBufferView(cbvIdx, va);
                ++cbvIdx;
                break;
            }
            case 7:   // type=7：SRV + 线性/WRAP 静态采样器（3D 噪声卷）
            case 3:   // type=3：SRV + 线性/CLAMP 静态采样器（光影包路径）
            case 1: {  // SRV：复制 texture view 的现有描述符
                D3D12_CPU_DESCRIPTOR_HANDLE dst{ cpu.ptr + (SIZE_T)srvIdx * gCtx.drawInc };
                if (!b.view || b.view->cpuHandle.ptr == 0) {
                    dbgLog("pushDesc[%u] INVALID view", (unsigned)i);
                    err = "pushDescriptors: missing view for SRV entry " + std::to_string(i);
                    return false;
                }
                // 关键修复：普通纹理（字体/logo/panorama 等）上传后处于 COMMON，
                // 采样前必须显式 transition 到 SHADER_RESOURCE，否则 D3D12 在
                // COMMON 状态采样是未定义行为（NVIDIA 驱动静默返回黑）→ 全黑屏。
                if (b.view->sourceTexture) {
                    if (b.view->sourceTexture->usage & 16) {
                        dbgLogDebug("pushDesc SRV: CUBE view=%p srcTex=%p -> SHADER_RESOURCE",
                            (void*)b.view, (void*)b.view->sourceTexture);
                    }
                    transitionTextureTo(ctx, b.view->sourceTexture,
                        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
                            | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE);
#if 1
                    // P20 诊断：首次 SRV 绑定读回纹理像素，确认纹理内容是否非空。
                    // deviceWaitIdle 开销大，仅首次执行（static 标志）。DEBUG 模式（gLogLevel>=3）才启用。
                    if (gLogLevel >= 3) {
                        static bool srk_done = false;
                        if (!srk_done) {
                            srk_done = true;
                            dbgLog("pushDesc SRV[0]: reading back sourceTexture pixels (may block)");
                            dbgReadbackTexturePixels(b.view->sourceTexture, "srv_tex_readback");
                        }
                    }
                    // P29 诊断：跟踪字体纹理（256×256 RGBA8）并每 30 帧读回一次，
                    // 验证字形数据是否正确上传到字体纹理。DEBUG 模式（gLogLevel>=3）才启用。
                    if (gLogLevel >= 3) {
                        static Dx12Object* fontTex = nullptr;
                        static int fontPdFrame = -1;
                        ID3D12Resource* rsrc = b.view->sourceTexture->resource.Get();
                        if (rsrc) {
                            D3D12_RESOURCE_DESC td = rsrc->GetDesc();
                            if (td.Width == 256 && td.Height == 256 &&
                                (b.view->sourceTexture->dxgiFormat == DXGI_FORMAT_R8G8B8A8_UNORM ||
                                 b.view->sourceTexture->dxgiFormat == DXGI_FORMAT_R8_UNORM)) {
                                if (fontTex != b.view->sourceTexture) {
                                    fontTex = b.view->sourceTexture;
                                    dbgLog("pushDesc SRV[diag]: font tex detected fmt=%d",
                                        (int)b.view->sourceTexture->dxgiFormat);
                                }
                            }
                        }
                        if (fontTex && ((int)ctx->fenceValue - fontPdFrame) >= 30) {
                            fontPdFrame = (int)ctx->fenceValue;
                            dbgLog("pushDesc SRV[diag]: periodic font tex readback (fence=%llu)",
                                (unsigned long long)ctx->fenceValue);
                            dbgReadbackTexturePixels(fontTex, "font_tex_readback");
                        }
                    }
#endif
                }
                gCtx.device->CopyDescriptorsSimple(1, dst, b.view->cpuHandle,
                    D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
                ++srvIdx;
                break;
            }
            case 2: {  // SRV：texel buffer
                D3D12_CPU_DESCRIPTOR_HANDLE dst{ cpu.ptr + (SIZE_T)srvIdx * gCtx.drawInc };
                if (!b.buffer || b.buffer->kind != Dx12Object::Kind::Buffer || !b.buffer->resource) {
                    dbgLog("pushDesc[%u] INVALID texel buffer", (unsigned)i);
                    err = "pushDescriptors: invalid texel buffer handle";
                    return false;
                }
                transitionBufferTo(ctx, b.buffer,
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
                        | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE);
                D3D12_SHADER_RESOURCE_VIEW_DESC srv{};
                srv.Format = toDxgiFormat(b.texelFormat);
                if (srv.Format == DXGI_FORMAT_UNKNOWN) {
                    err = "pushDescriptors: unsupported texel buffer format " + std::to_string(b.texelFormat);
                    return false;
                }
                srv.ViewDimension = D3D12_SRV_DIMENSION_BUFFER;
                srv.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
                UINT elementBytes = std::max<UINT>(1u, blockSizeFor(srv.Format));
                srv.Buffer.FirstElement = (UINT)(b.offset / elementBytes);
                srv.Buffer.NumElements = (UINT)(b.length / elementBytes);
                gCtx.device->CreateShaderResourceView(b.buffer->resource.Get(), &srv, dst);
                ++srvIdx;
                break;
            }
            default:
                if (b.type == 5) {  // UAV：结构化缓冲（SSBO）
                    D3D12_CPU_DESCRIPTOR_HANDLE dst{
                        cpu.ptr + (SIZE_T)(srvCount + uavIdx) * gCtx.drawInc };
                    if (!b.buffer || b.buffer->kind != Dx12Object::Kind::Buffer
                        || !b.buffer->resource) {
                        err = "pushDescriptors: invalid buffer for UAV entry " + std::to_string(i);
                        return false;
                    }
                    if (!(b.buffer->usage & kBufferUsageUav)) {
                        err = "pushDescriptors: UAV buffer was not created with kBufferUsageUav (1024)";
                        return false;
                    }
                    transitionBufferTo(ctx, b.buffer, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
                    const UINT stride = (UINT)std::max(1, b.texelFormat);
                    D3D12_UNORDERED_ACCESS_VIEW_DESC uav{};
                    uav.Format = DXGI_FORMAT_UNKNOWN;
                    uav.ViewDimension = D3D12_UAV_DIMENSION_BUFFER;
                    uav.Buffer.FirstElement = (UINT)(b.offset / stride);
                    uav.Buffer.NumElements = (UINT)(b.length / stride);
                    uav.Buffer.StructureByteStride = stride;
                    uav.Buffer.CounterOffsetInBytes = 0;
                    uav.Buffer.Flags = D3D12_BUFFER_UAV_FLAG_NONE;
                    gCtx.device->CreateUnorderedAccessView(b.buffer->resource.Get(),
                        nullptr, &uav, dst);
                    ++uavIdx;
                    break;
                }
                if (b.type == 6) {  // SRV：结构化缓冲（SSBO 只读）
                    D3D12_CPU_DESCRIPTOR_HANDLE dst{ cpu.ptr + (SIZE_T)srvIdx * gCtx.drawInc };
                    if (!b.buffer || b.buffer->kind != Dx12Object::Kind::Buffer
                        || !b.buffer->resource) {
                        err = "pushDescriptors: invalid buffer for structured SRV entry "
                            + std::to_string(i);
                        return false;
                    }
                    transitionBufferTo(ctx, b.buffer,
                        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
                            | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE);
                    const UINT stride = (UINT)std::max(1, b.texelFormat);
                    D3D12_SHADER_RESOURCE_VIEW_DESC srv{};
                    srv.Format = DXGI_FORMAT_UNKNOWN;
                    srv.ViewDimension = D3D12_SRV_DIMENSION_BUFFER;
                    srv.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
                    srv.Buffer.FirstElement = (UINT)(b.offset / stride);
                    srv.Buffer.NumElements = (UINT)(b.length / stride);
                    srv.Buffer.StructureByteStride = stride;
                    srv.Buffer.Flags = D3D12_BUFFER_SRV_FLAG_NONE;
                    gCtx.device->CreateShaderResourceView(b.buffer->resource.Get(),
                        &srv, dst);
                    ++srvIdx;
                    break;
                }
                err = "pushDescriptors: unknown binding type " + std::to_string(b.type);
                return false;
        }
    }
    // 690 fix：反射出的额外 SRV/UAV range 的 NULL 描述符。位置紧跟真实 SRV/UAV
    // 之后（slot = base + srvCount ... / base + totalSrv ...），顺序与
    // createGraphicsPipeline 追加 range 的顺序一致。pResource=nullptr 即合法的
    // NULL descriptor（采样读 0、Load 返回 0），不是未初始化槽位。
    for (UINT k = 0; k < extraSrv; ++k) {
        D3D12_CPU_DESCRIPTOR_HANDLE dst{ cpu.ptr + (SIZE_T)(srvCount + k) * gCtx.drawInc };
        D3D12_SHADER_RESOURCE_VIEW_DESC nd{};
        nd.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
        nd.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE2D;
        nd.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
        nd.Texture2D.MostDetailedMip = 0;
        nd.Texture2D.MipLevels = 1;
        gCtx.device->CreateShaderResourceView(nullptr, &nd, dst);
    }
    for (UINT k = 0; k < extraUav; ++k) {
        D3D12_CPU_DESCRIPTOR_HANDLE dst{ cpu.ptr + (SIZE_T)(totalSrv + k) * gCtx.drawInc };
        D3D12_UNORDERED_ACCESS_VIEW_DESC nd{};
        nd.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
        nd.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE2D;
        gCtx.device->CreateUnorderedAccessView(nullptr, nullptr, &nd, dst);
    }
    ctx->nextDrawSlot += totalSrv + totalUav;
    // SRV 表位于 root 参数索引 cbvCount（在 CBV root descriptor 之后），
    // UAV 表紧随其后（cbvCount + 1，仅当本管线存在 SRV 表时偏移 1）。
    // gpuRoot 必须指向本帧实际写入位置（ring buffer 偏移 base），
    // 而不是 heap 起始处。否则多帧飞环时每帧的命令列表都把根表绑定到
    // 同一 GPU 地址（heap start），导致 GPU 读到前帧残留的描述符 → 黑屏。
    if (totalSrv > 0) {
        D3D12_GPU_DESCRIPTOR_HANDLE gpuRoot =
            gCtx.drawHeap->GetGPUDescriptorHandleForHeapStart();
        gpuRoot.ptr += base;
        // P20：诊断 root descriptor table 绑定地址（指向本帧写入位置）
        static UINT64 lastGpuFrame = 0;
        if ((UINT64)ctx->fenceValue != lastGpuFrame) {
            lastGpuFrame = (UINT64)ctx->fenceValue;
            dbgLogDebug("pushDesc SET_ROOT_TABLE[%u]: heapBase=%llx writeBase=%llx slotCount=%u extra=%u",
                cbvCount,
                (unsigned long long)gCtx.drawHeap->GetGPUDescriptorHandleForHeapStart().ptr,
                (unsigned long long)base, (unsigned)totalSrv, (unsigned)extraSrv);
        }
        ctx->commandList->SetGraphicsRootDescriptorTable(cbvCount, gpuRoot);
    }
    if (totalUav > 0) {
        D3D12_GPU_DESCRIPTOR_HANDLE gpuRoot =
            gCtx.drawHeap->GetGPUDescriptorHandleForHeapStart();
        gpuRoot.ptr += base + (SIZE_T)totalSrv * gCtx.drawInc;
        ctx->commandList->SetGraphicsRootDescriptorTable(
            cbvCount + (totalSrv > 0 ? 1u : 0u), gpuRoot);
        // UAV 之间的写后读必须显式插 UAV barrier（状态过渡不覆盖这一语义）。
        for (UINT i = 0; i < count; ++i) {
            const DrawBinding& b = bindings[i];
            if (b.type != 5 || !b.buffer || !b.buffer->resource) continue;
            D3D12_RESOURCE_BARRIER barrier{};
            barrier.Type = D3D12_RESOURCE_BARRIER_TYPE_UAV;
            barrier.Flags = D3D12_RESOURCE_BARRIER_FLAG_NONE;
            barrier.UAV.pResource = b.buffer->resource.Get();
            ctx->commandList->ResourceBarrier(1, &barrier);
        }
    }
    return true;
}

// ---------------------------------------------------------------------------
// P33 async：把瞬时描述符写到 drawHeap 的绝对槽位（worker 分区区域内）。
// 不做 transition（bundle 内禁止 ResourceBarrier），调用方须先在主列表上过渡。
// ---------------------------------------------------------------------------
namespace {

// 绝对槽位 -> drawHeap 的 CPU 句柄。
D3D12_CPU_DESCRIPTOR_HANDLE drawHeapCpuSlot(UINT slot) {
    D3D12_CPU_DESCRIPTOR_HANDLE h = gCtx.drawHeap->GetCPUDescriptorHandleForHeapStart();
    h.ptr += (SIZE_T)slot * gCtx.drawInc;
    return h;
}

bool drawHeapSlotInRange(UINT slot, const char* what, std::string& err) {
    if (!gCtx.drawHeap || !gCtx.device) {
        err = std::string(what) + ": drawHeap/device not ready";
        return false;
    }
    if (slot >= (UINT)gCtx.drawHeap->GetDesc().NumDescriptors) {
        err = std::string(what) + ": slot out of range";
        return false;
    }
    return true;
}

}  // namespace

bool writeCBVToDrawHeap(UINT slot, Dx12Object* buf, long long offset, long long size,
    std::string& err) {
    if (!drawHeapSlotInRange(slot, "writeCBVToDrawHeap", err)) return false;
    if (!buf || buf->kind != Dx12Object::Kind::Buffer || !buf->resource) {
        err = "writeCBVToDrawHeap: invalid buffer";
        return false;
    }
    D3D12_CONSTANT_BUFFER_VIEW_DESC cbv{};
    cbv.BufferLocation = buf->resource->GetGPUVirtualAddress() + (UINT64)offset;
    UINT64 cbvSize = (UINT64)size;
    cbvSize = (cbvSize + 255) & ~255ULL;
    if (cbvSize == 0) cbvSize = 256;
    cbv.SizeInBytes = (UINT)cbvSize;
    gCtx.device->CreateConstantBufferView(&cbv, drawHeapCpuSlot(slot));
    return true;
}

bool writeTextureSRVToDrawHeap(UINT slot, Dx12Object* view, std::string& err) {
    if (!drawHeapSlotInRange(slot, "writeTextureSRVToDrawHeap", err)) return false;
    if (!view || view->cpuHandle.ptr == 0) {
        err = "writeTextureSRVToDrawHeap: invalid texture view";
        return false;
    }
    gCtx.device->CopyDescriptorsSimple(1, drawHeapCpuSlot(slot), view->cpuHandle,
        D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
    return true;
}

bool writeBufferSRVToDrawHeap(UINT slot, Dx12Object* buf, long long offset,
    long long length, int texelFormat, std::string& err) {
    if (!drawHeapSlotInRange(slot, "writeBufferSRVToDrawHeap", err)) return false;
    if (!buf || buf->kind != Dx12Object::Kind::Buffer || !buf->resource) {
        err = "writeBufferSRVToDrawHeap: invalid buffer";
        return false;
    }
    D3D12_SHADER_RESOURCE_VIEW_DESC srv{};
    srv.Format = toDxgiFormat(texelFormat);
    if (srv.Format == DXGI_FORMAT_UNKNOWN) {
        err = "writeBufferSRVToDrawHeap: unsupported texel buffer format "
            + std::to_string(texelFormat);
        return false;
    }
    srv.ViewDimension = D3D12_SRV_DIMENSION_BUFFER;
    srv.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
    UINT elementBytes = std::max<UINT>(1u, blockSizeFor(srv.Format));
    srv.Buffer.FirstElement = (UINT)((UINT64)offset / elementBytes);
    srv.Buffer.NumElements = (UINT)((UINT64)length / elementBytes);
    gCtx.device->CreateShaderResourceView(buf->resource.Get(), &srv, drawHeapCpuSlot(slot));
    return true;
}

bool drawIndexedInstanced(CommandContext* ctx, UINT indexCount, UINT instanceCount,
    INT startIndexLocation, INT baseVertexLocation, UINT startInstanceLocation, std::string& err) {
    if (!ctx || !ctx->listOpen) { err = "drawIndexed: no open command list"; return false; }
    if (!ctx->inRenderPass) { err = "drawIndexed: no open render pass"; return false; }
    // P17 诊断：每次 drawIndexed 都记录（验证 GUI pass 是否有实际 draw call）
    // 使用静态计数器区分同一 command list 内的多个 pass（如 512x256 + 854x480）
    static UINT64 lastFence = 0;
    static int passCount = 0;
    if (ctx->fenceValue != lastFence) {
        lastFence = ctx->fenceValue;
        passCount = 0;
    }
    passCount++;
    // P27：drawIndexed 每 draw 一次（重帧上万次），降级为 DEBUG 日志。
    if (indexCount == 0) {
        DBG_LOG_DEBUG("drawIndexed[%llu] PASS#%d: ZERO-COUNT (skip) topo=%d",
            (unsigned long long)ctx->fenceValue, passCount,
            (int)(ctx->currentPipeline ? ctx->currentPipeline->topology : -1));
    } else {
        DBG_LOG_DEBUG("drawIndexed[%llu] PASS#%d: count=%u inst=%u first=%d base=%d topo=%d",
            (unsigned long long)ctx->fenceValue, passCount, indexCount, instanceCount,
            startIndexLocation, baseVertexLocation,
            (int)(ctx->currentPipeline ? ctx->currentPipeline->topology : -1));
    }
    // P17：标记当前 render pass 的所有 color target 为"已写入"
    for (size_t i = 0; i < ctx->activeColorTargets.size(); ++i) {
        if (i < ctx->activeColorTargetsTouched.size())
            ctx->activeColorTargetsTouched[i] = true;
    }
    ctx->colorTargetsWritten = true;
    DBG_LOG_DEBUG("drawIndexed[%llu] colorTargetsWritten -> %d",
        (unsigned long long)ctx->fenceValue, (int)ctx->colorTargetsWritten);
    ctx->commandList->DrawIndexedInstanced(indexCount, instanceCount,
        startIndexLocation, baseVertexLocation, startInstanceLocation);
#ifdef DIAG_READBACK_COLOR_TEX
    // P20 诊断：drawIndexed 后立即读回 color target，确认绘制是否写入像素。
    // 只执行一次（static 标志），避免每帧 deviceWaitIdle 的开销。
    {
        static bool dr_done = false;
        if (!dr_done && !ctx->activeColorTargets.empty()) {
            dr_done = true;
            Dx12Object* ct = ctx->activeColorTargets[0];
            dbgLog("drawIdx[diag]: reading back activeColorTarget[0] after draw");
            dbgReadbackTexturePixels(ct, "color_after_draw");
        }
    }
#endif
    return true;
}

bool drawInstanced(CommandContext* ctx, UINT vertexCount, UINT instanceCount,
    UINT firstVertex, UINT startInstanceLocation, std::string& err) {
    if (!ctx || !ctx->listOpen) { err = "draw: no open command list"; return false; }
    if (!ctx->inRenderPass) { err = "draw: no open render pass"; return false; }
    DBG_LOG_DEBUG("draw: vertexCount=%u instance=%u firstVertex=%u",
        vertexCount, instanceCount, firstVertex);
    // ERROR 538 归因（仅 DX12_DBG_PASSFLOW=1 的排障会话，非索引 draw 在 GUI 里
    // 数量很大）：记录本 draw 的管线指针 + 每个颜色附件的"本 list 跟踪状态"。
    // 加上 pass-begin/barrier 的 flow 日志，就能重建"哪一步把 RTV 资源变成 0xC0"。
    if (passFlowEnabled()) {
        std::string attached;
        for (Dx12Object* t : ctx->activeColorTargets) {
            if (!t || !t->resource) continue;
            D3D12_RESOURCE_STATES tracked = D3D12_RESOURCE_STATE_COMMON;
            auto it = ctx->resourceState.find(t->resource.Get());
            if (it != ctx->resourceState.end()) tracked = it->second;
            attached += " [" + objectDebugName(t->resource.Get()) +
                " tracked=" + stateNameFor(tracked) + "]";
        }
        diagLogLine("dx12-device: drawInstanced fence=%llu vtx=%u inst=%u pipeline=%p "
                    "colorTargets=%s", (unsigned long long)ctx->fenceValue,
            vertexCount, instanceCount, (void*)ctx->currentPipeline,
            attached.empty() ? " none" : attached.c_str());
    }
    ctx->commandList->DrawInstanced(vertexCount, instanceCount, firstVertex, startInstanceLocation);
    return true;
}

bool drawIndexedIndirect(CommandContext* ctx, Dx12Object* commands, long long offset,
    UINT drawCount, std::string& err) {
    if (!ctx || !ctx->listOpen) { err = "drawIndexedIndirect: no open command list"; return false; }
    if (!ctx->inRenderPass) { err = "drawIndexedIndirect: no open render pass"; return false; }
    if (!commands || commands->kind != Dx12Object::Kind::Buffer) {
        err = "drawIndexedIndirect: invalid buffer handle"; return false;
    }
    if (!gCtx.cmdSigIndexed) { err = "drawIndexedIndirect: no indexed command signature"; return false; }
    // ExecuteIndirect 要求参数缓冲处于 INDIRECT_ARGUMENT 状态；compute 生成参数时
    // 它上一刻是 UNORDERED_ACCESS，这里按跟踪状态切过去（endCommandList 会回切 COMMON）。
    transitionBufferTo(ctx, commands, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT);
    ctx->commandList->ExecuteIndirect(gCtx.cmdSigIndexed.Get(), drawCount,
        commands->resource.Get(), (UINT64)offset, nullptr, 0);
    return true;
}

bool drawIndexedIndirectCount(CommandContext* ctx, Dx12Object* commands, long long offset,
    Dx12Object* countBuffer, long long countOffset, UINT maxCommandCount,
    std::string& err) {
    if (!ctx || !ctx->listOpen) { err = "drawIndexedIndirectCount: no open command list"; return false; }
    if (!ctx->inRenderPass) { err = "drawIndexedIndirectCount: no open render pass"; return false; }
    if (!commands || commands->kind != Dx12Object::Kind::Buffer) {
        err = "drawIndexedIndirectCount: invalid commands buffer"; return false;
    }
    if (!countBuffer || countBuffer->kind != Dx12Object::Kind::Buffer) {
        err = "drawIndexedIndirectCount: invalid count buffer"; return false;
    }
    if (!gCtx.cmdSigIndexed) {
        err = "drawIndexedIndirectCount: no indexed command signature"; return false;
    }
    // 参数缓冲和计数缓冲都必须是 INDIRECT_ARGUMENT。计数缓冲通常刚被 compute
    // 以 UAV 写完，这里按跟踪状态切过去（endCommandList 会回切 COMMON）。
    transitionBufferTo(ctx, commands, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT);
    transitionBufferTo(ctx, countBuffer, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT);
    ctx->commandList->ExecuteIndirect(gCtx.cmdSigIndexed.Get(), maxCommandCount,
        commands->resource.Get(), (UINT64)offset,
        countBuffer->resource.Get(), (UINT64)countOffset);
    return true;
}

bool drawIndirect(CommandContext* ctx, Dx12Object* commands, long long offset,
    UINT drawCount, std::string& err) {
    if (!ctx || !ctx->listOpen) { err = "drawIndirect: no open command list"; return false; }
    if (!ctx->inRenderPass) { err = "drawIndirect: no open render pass"; return false; }
    if (!commands || commands->kind != Dx12Object::Kind::Buffer) {
        err = "drawIndirect: invalid buffer handle"; return false;
    }
    if (!gCtx.cmdSigNonIndexed) { err = "drawIndirect: no non-indexed command signature"; return false; }
    transitionBufferTo(ctx, commands, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT);
    ctx->commandList->ExecuteIndirect(gCtx.cmdSigNonIndexed.Get(), drawCount,
        commands->resource.Get(), (UINT64)offset, nullptr, 0);
    return true;
}

// ---------------------------------------------------------------------------
// P6 诊断：读回纹理/buffer 内容（纯色黑屏定位用）。
// 内部先等 GPU 空闲（已提交命令全部完成、资源隐式 decay 回初始状态），再用
// 一次性命令列表拷贝到 readback staging。调用点每 ~60 帧触发一次，同步开销可忽略。
// ---------------------------------------------------------------------------

void dbgReadbackTexturePixels(Dx12Object* tex, const char* tag) {
    // P33: 禁止在 ASYNC 管道活跃时执行读回——static command list 会竞争
    //      gCtx.queue 与 render thread 的 submitCommandList，触发
    //      "Command lists must be closed before execution" → device removed。
    if (gAsyncRenderCtx != nullptr) return;
    if (!tex || tex->kind != Dx12Object::Kind::Texture || !tex->resource) return;
    std::string err;
    if (!deviceWaitIdle(err)) return;
    ID3D12Resource* r = tex->resource.Get();
    D3D12_RESOURCE_DESC td = r->GetDesc();
    UINT w = (UINT)td.Width, h = td.Height;
    if (w == 0 || h == 0 || w > 16384 || h > 16384) return;

    // 根据纹理实际格式计算每像素字节数和读回足迹格式。
    // 硬编码 R8G8B8A8_UNORM（原代码）对 R16 类格式（fmt=28/30/31等）会导致
    // 字节偏移错位（*4 vs *8）和 staging buffer 容量不足（total 减半）。
    DXGI_FORMAT fmt = td.Format;
    UINT bpp = 4;
    DXGI_FORMAT fbFmt = DXGI_FORMAT_R8G8B8A8_UNORM;
    switch (fmt) {
        case DXGI_FORMAT_R8G8B8A8_UNORM:
        case DXGI_FORMAT_R8G8B8A8_UINT:
        case DXGI_FORMAT_B8G8R8A8_UNORM:
        case DXGI_FORMAT_R8G8B8A8_SNORM:
        case DXGI_FORMAT_R8G8B8A8_SINT:
            bpp = 4; fbFmt = DXGI_FORMAT_R8G8B8A8_UNORM; break;
        case DXGI_FORMAT_R16G16B16A16_UNORM:
        case DXGI_FORMAT_R16G16B16A16_SNORM:
        case DXGI_FORMAT_R16G16B16A16_UINT:
        case DXGI_FORMAT_R16G16B16A16_SINT:
        case DXGI_FORMAT_R16G16B16A16_FLOAT:
            bpp = 8; fbFmt = DXGI_FORMAT_R16G16B16A16_UNORM; break;
        case DXGI_FORMAT_R32G32B32A32_FLOAT:
        case DXGI_FORMAT_R32G32B32A32_UINT:
        case DXGI_FORMAT_R32G32B32A32_SINT:
            bpp = 16; fbFmt = DXGI_FORMAT_R32G32_FLOAT; break;
        case DXGI_FORMAT_R8_UNORM:
        case DXGI_FORMAT_R8_UINT:
        case DXGI_FORMAT_R8_SNORM:
        case DXGI_FORMAT_R8_SINT:
            bpp = 1; fbFmt = DXGI_FORMAT_R8_UNORM; break;
        default:
            // 未知格式：按4字节处理（多数常见格式兼容）
            bpp = 4; fbFmt = DXGI_FORMAT_R8G8B8A8_UNORM; break;
    }
    UINT64 rowBytes = (UINT64)w * bpp;
    UINT64 pitch = (rowBytes + D3D12_TEXTURE_DATA_PITCH_ALIGNMENT - 1)
        & ~(UINT64)(D3D12_TEXTURE_DATA_PITCH_ALIGNMENT - 1);
    UINT64 total = pitch * h;

    static ComPtr<ID3D12Resource> staging;
    if (!staging || staging->GetDesc().Width < total) {
        D3D12_RESOURCE_DESC desc{};
        desc.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER;
        desc.Width = total;
        desc.Height = 1;
        desc.DepthOrArraySize = 1;
        desc.MipLevels = 1;
        desc.SampleDesc.Count = 1;
        desc.Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR;
        desc.Flags = D3D12_RESOURCE_FLAG_NONE;
        D3D12_HEAP_PROPERTIES hp{};
        hp.Type = D3D12_HEAP_TYPE_READBACK;
        hp.CPUPageProperty = D3D12_CPU_PAGE_PROPERTY_UNKNOWN;
        hp.MemoryPoolPreference = D3D12_MEMORY_POOL_UNKNOWN;
        hp.CreationNodeMask = 0;
        hp.VisibleNodeMask = 0;
        if (FAILED(gCtx.device->CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE,
            &desc, D3D12_RESOURCE_STATE_COPY_DEST, nullptr, IID_PPV_ARGS(&staging)))) return;
    }
    static ComPtr<ID3D12CommandAllocator> alloc;
    static ComPtr<ID3D12GraphicsCommandList> cl;
    if (!alloc && FAILED(gCtx.device->CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT,
            IID_PPV_ARGS(&alloc)))) return;
    if (!cl) {
        if (FAILED(gCtx.device->CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT,
                alloc.Get(), nullptr, IID_PPV_ARGS(&cl)))) return;
    } else {
        alloc->Reset();
        cl->Reset(alloc.Get(), nullptr);
    }
    // deviceWaitIdle 后未保持状态的纹理隐式 decay 回 COMMON。
    D3D12_RESOURCE_BARRIER b{};
    b.Type = D3D12_RESOURCE_BARRIER_TYPE_TRANSITION;
    b.Transition.pResource = r;
    b.Transition.Subresource = D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES;
    b.Transition.StateBefore = D3D12_RESOURCE_STATE_COMMON;
    b.Transition.StateAfter = D3D12_RESOURCE_STATE_COPY_SOURCE;
    cl->ResourceBarrier(1, &b);

    D3D12_TEXTURE_COPY_LOCATION src{};
    src.pResource = r;
    src.Type = D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX;
    src.SubresourceIndex = 0;
    D3D12_TEXTURE_COPY_LOCATION dst{};
    dst.pResource = staging.Get();
    dst.Type = D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT;
    dst.PlacedFootprint.Offset = 0;
    dst.PlacedFootprint.Footprint.Format = fbFmt;
    dst.PlacedFootprint.Footprint.Width = w;
    dst.PlacedFootprint.Footprint.Height = h;
    dst.PlacedFootprint.Footprint.Depth = 1;
    dst.PlacedFootprint.Footprint.RowPitch = (UINT)pitch;
    cl->CopyTextureRegion(&dst, 0, 0, 0, &src, nullptr);

    b.Transition.StateBefore = D3D12_RESOURCE_STATE_COPY_SOURCE;
    b.Transition.StateAfter = D3D12_RESOURCE_STATE_COMMON;
    cl->ResourceBarrier(1, &b);
    cl->Close();

    ID3D12CommandList* lists[] = { cl.Get() };
    gCtx.queue->ExecuteCommandLists(1, lists);
    UINT64 fv = ++gCtx.queueFenceValue;
    if (FAILED(gCtx.queue->Signal(gCtx.queueFence.Get(), fv))) return;
    if (!waitForQueueFenceValue(fv, 5'000'000'000ULL, err)) return;

    void* ptr = nullptr;
    if (FAILED(staging->Map(0, nullptr, &ptr))) return;
    const uint8_t* base = (const uint8_t*)ptr;
    int xs[3] = { 0, (int)w / 2, (int)w - 1 };
    int ys[3] = { 0, (int)h / 2, (int)h - 1 };
    for (int yi = 0; yi < 3; ++yi) {
        for (int xi = 0; xi < 3; ++xi) {
            const uint8_t* p = base + (UINT64)ys[yi] * pitch + (UINT64)xs[xi] * bpp;
            dbgLog("rbTex[%s][%ux%u] (%d,%d) = RGBA(%3d,%3d,%3d,%3d)",
                tag, w, h, xs[xi], ys[yi], p[0], p[1], p[2], p[3]);
        }
    }
    if (gLogLevel >= 3) dbgDumpPixelsToFile(base, w, h, pitch, tag);
    staging->Unmap(0, nullptr);
}

// P6 诊断：把 RGBA8 像素完整导出（BMP 文件 + 日志 ASCII 缩略图）。
// BMP：32bpp BGRA，bottom-up 行序，写到当前工作目录 dx12_dump_<tag>.bmp。
// ASCII：缩略到 <=96 列，亮度映射 .:-=+*#%@ 字符，高饱和度用色相字母标注
// （R/G/B/Y/M/C），用于快速识别画面内容（全景/按钮/文字）。
void dbgDumpPixelsToFile(const uint8_t* rgba, UINT w, UINT h, UINT64 pitch,
    const char* tag) {
    if (!rgba || w == 0 || h == 0 || w > 16384 || h > 16384) return;

    // ---- 1) 写 BMP 文件 ----
    {
        char path[256];
        snprintf(path, sizeof(path), "dx12_dump_%s.bmp", tag);
        FILE* f = fopen(path, "wb");
        if (f) {
            UINT64 rowBytes = (UINT64)w * 4;
            UINT64 padded = (rowBytes + 3) & ~3ULL;  // BMP 行 4 字节对齐（RGBA 已对齐）
            UINT64 imgSize = padded * h;
            uint32_t bfSize = (uint32_t)(54 + imgSize);
            // BITMAPFILEHEADER (14)
            uint8_t hdr[54] = {0};
            hdr[0] = 'B'; hdr[1] = 'M';
            hdr[2] = (uint8_t)(bfSize & 0xFF); hdr[3] = (uint8_t)((bfSize >> 8) & 0xFF);
            hdr[4] = (uint8_t)((bfSize >> 16) & 0xFF); hdr[5] = (uint8_t)((bfSize >> 24) & 0xFF);
            hdr[10] = 54;  // pixel data offset
            // BITMAPINFOHEADER (40)
            hdr[14] = 40;
            hdr[18] = (uint8_t)(w & 0xFF); hdr[19] = (uint8_t)((w >> 8) & 0xFF);
            hdr[20] = (uint8_t)((w >> 16) & 0xFF); hdr[21] = (uint8_t)((w >> 24) & 0xFF);
            uint32_t hh = h;
            hdr[22] = (uint8_t)(hh & 0xFF); hdr[23] = (uint8_t)((hh >> 8) & 0xFF);
            hdr[24] = (uint8_t)((hh >> 16) & 0xFF); hdr[25] = (uint8_t)((hh >> 24) & 0xFF);
            hdr[26] = 1;    // planes
            hdr[28] = 32;   // bpp
            hdr[34] = (uint8_t)(imgSize & 0xFF); hdr[35] = (uint8_t)((imgSize >> 8) & 0xFF);
            hdr[36] = (uint8_t)((imgSize >> 16) & 0xFF); hdr[37] = (uint8_t)((imgSize >> 24) & 0xFF);
            fwrite(hdr, 1, 54, f);
            // bottom-up：BMP 首行是图片最后一行
            for (UINT y = h; y > 0; --y) {
                const uint8_t* row = rgba + (UINT64)(y - 1) * pitch;
                for (UINT x = 0; x < w; ++x) {
                    uint8_t bgr[4];
                    bgr[0] = row[x * 4 + 2];  // B
                    bgr[1] = row[x * 4 + 1];  // G
                    bgr[2] = row[x * 4 + 0];  // R
                    bgr[3] = row[x * 4 + 3];  // A
                    fwrite(bgr, 1, 4, f);
                }
            }
            fclose(f);
            dbgLog("dump[%s] BMP saved %ux%u -> %s (rgba=%p)", tag, w, h, path,
                (const void*)rgba);
        } else {
            dbgLog("dump[%s] BMP open failed (%s)", tag, path);
        }
    }

    // ---- 2) 日志 ASCII 缩略图（亮度字符 + 色相字母）----
    const int cols = 96;
    const char* lumaChars = " .:-=+*#%@";
    int rows = (int)((UINT64)h * cols / w);
    if (rows < 1) rows = 1;
    if (rows > 64) rows = 64;
    std::string art;
    art.reserve((size_t)cols * rows + rows);
    for (int ry = 0; ry < rows; ++ry) {
        UINT y0 = (UINT)((UINT64)ry * h / rows);
        UINT y1 = (UINT)((UINT64)(ry + 1) * h / rows);
        if (y1 <= y0) y1 = y0 + 1;
        if (y1 > h) y1 = h;
        for (int rx = 0; rx < cols; ++rx) {
            UINT x0 = (UINT)((UINT64)rx * w / cols);
            UINT x1 = (UINT)((UINT64)(rx + 1) * w / cols);
            if (x1 <= x0) x1 = x0 + 1;
            if (x1 > w) x1 = w;
            unsigned r = 0, g = 0, b = 0, a = 0;
            UINT cnt = 0;
            for (UINT y = y0; y < y1; ++y) {
                const uint8_t* row = rgba + (UINT64)y * pitch;
                for (UINT x = x0; x < x1; ++x) {
                    r += row[x * 4 + 0];
                    g += row[x * 4 + 1];
                    b += row[x * 4 + 2];
                    a += row[x * 4 + 3];
                    ++cnt;
                }
            }
            if (cnt == 0) { art += ' '; continue; }
            r /= cnt; g /= cnt; b /= cnt; a /= cnt;
            // 亮度 + 饱和度（判断用亮度字符还是色相字母）
            int mx = (int)r, mn = (int)r;
            if ((int)g > mx) mx = g; if ((int)b > mx) mx = b;
            if ((int)g < mn) mn = g; if ((int)b < mn) mn = b;
            int luma = (r * 299 + g * 587 + b * 114) / 1000;
            int sat = (mx == 0) ? 0 : (mx - mn) * 255 / mx;
            if (sat > 90 && luma > 40) {
                // 高饱和度：用色相字母标出主色
                char hue = '?';
                if (r > g && r > b) hue = 'R';
                else if (g > r && g > b) hue = 'G';
                else if (b > r && b > g) hue = 'B';
                else if (r > 120 && g > 120 && b < 90) hue = 'Y';
                else if (r > 120 && b > 120 && g < 90) hue = 'M';
                else if (g > 120 && b > 120 && r < 90) hue = 'C';
                else if (r > 180 && g > 180 && b > 180) hue = 'W';
                art += hue;
            } else {
                int idx = luma * 9 / 255;
                if (idx > 9) idx = 9;
                art += lumaChars[idx];
            }
        }
        art += '\n';
    }
    dbgLog("dump[%s] ASCII %dx%d (grid %dx%d):\n%s", tag, w, h, cols, rows,
        art.c_str());
}

void dbgReadbackBufferBytes(Dx12Object* buf, long long offset, int len, const char* tag) {
    // P33: 禁止在 ASYNC 管道活跃时执行读回——static command list 会竞争
    //      gCtx.queue 与 render thread 的 submitCommandList。
    if (gAsyncRenderCtx != nullptr) return;
    if (!buf || buf->kind != Dx12Object::Kind::Buffer || !buf->resource) return;
    if (offset < 0 || offset >= buf->size) return;
    long long avail = buf->size - offset;
    if (len <= 0) len = (int)std::min(avail, 128LL);
    len = (int)std::min((long long)len, avail);
    if (len <= 0) return;

    void* ptr = nullptr;
    ID3D12Resource* unmapRes = nullptr;
    if (buf->heapType != D3D12_HEAP_TYPE_DEFAULT) {
        // S3：UPLOAD / READBACK 堆都是 CPU 可见的，直接 Map 读——**不能**对它们
        // 发 transition barrier（旧代码只把 UPLOAD 走这条分支，READBACK 落到下面
        // 的 GPU 拷贝路径，那里对 READBACK 资源发 COMMON→COPY_SOURCE 是非法的）。
        // UPLOAD：CPU 写入立即可见；READBACK：先等 GPU 写完（队列 fence 完成）。
        // P26 fix：必须带 offset 的 D3D12_RANGE，否则 Map 返回的指针恒指向缓冲区
        // 基址，offset>0 时读到错误位置（日志 rbBuf[ubo] off=256 读到 base 内容 →
        // 误判 UBO 为垃圾）。
        if (buf->heapType == D3D12_HEAP_TYPE_READBACK) {
            std::string werr;
            if (!deviceWaitIdle(werr)) return;
        }
        D3D12_RANGE range{ (SIZE_T)offset, (SIZE_T)(offset + len) };
        if (FAILED(buf->resource->Map(0, &range, &ptr))) return;
        unmapRes = buf->resource.Get();
    } else {
        std::string err;
        if (!deviceWaitIdle(err)) return;
        UINT64 total = ((UINT64)len + 255) & ~255ULL;
        static ComPtr<ID3D12Resource> staging;
        if (!staging || staging->GetDesc().Width < total) {
            D3D12_RESOURCE_DESC desc{};
            desc.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER;
            desc.Width = total;
            desc.Height = 1;
            desc.DepthOrArraySize = 1;
            desc.MipLevels = 1;
            desc.SampleDesc.Count = 1;
            desc.Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR;
            desc.Flags = D3D12_RESOURCE_FLAG_NONE;
            D3D12_HEAP_PROPERTIES hp{};
            hp.Type = D3D12_HEAP_TYPE_READBACK;
            hp.CPUPageProperty = D3D12_CPU_PAGE_PROPERTY_UNKNOWN;
            hp.MemoryPoolPreference = D3D12_MEMORY_POOL_UNKNOWN;
            hp.CreationNodeMask = 0;
            hp.VisibleNodeMask = 0;
            if (FAILED(gCtx.device->CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE,
                &desc, D3D12_RESOURCE_STATE_COPY_DEST, nullptr, IID_PPV_ARGS(&staging)))) return;
        }
        static ComPtr<ID3D12CommandAllocator> alloc;
        static ComPtr<ID3D12GraphicsCommandList> cl;
        if (!alloc && FAILED(gCtx.device->CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT,
                IID_PPV_ARGS(&alloc)))) return;
        if (!cl) {
            if (FAILED(gCtx.device->CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT,
                    alloc.Get(), nullptr, IID_PPV_ARGS(&cl)))) return;
        } else {
            alloc->Reset();
            cl->Reset(alloc.Get(), nullptr);
        }
        D3D12_RESOURCE_BARRIER b{};
        b.Type = D3D12_RESOURCE_BARRIER_TYPE_TRANSITION;
        b.Transition.pResource = buf->resource.Get();
        b.Transition.Subresource = D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES;
        b.Transition.StateBefore = D3D12_RESOURCE_STATE_COMMON;
        b.Transition.StateAfter = D3D12_RESOURCE_STATE_COPY_SOURCE;
        cl->ResourceBarrier(1, &b);
        cl->CopyBufferRegion(staging.Get(), 0, buf->resource.Get(), (UINT64)offset, (UINT64)len);
        b.Transition.StateBefore = D3D12_RESOURCE_STATE_COPY_SOURCE;
        b.Transition.StateAfter = D3D12_RESOURCE_STATE_COMMON;
        cl->ResourceBarrier(1, &b);
        cl->Close();

        ID3D12CommandList* lists[] = { cl.Get() };
        gCtx.queue->ExecuteCommandLists(1, lists);
        UINT64 fv = ++gCtx.queueFenceValue;
        if (FAILED(gCtx.queue->Signal(gCtx.queueFence.Get(), fv))) return;
        if (!waitForQueueFenceValue(fv, 5'000'000'000ULL, err)) return;
        if (FAILED(staging->Map(0, nullptr, &ptr))) return;
        unmapRes = staging.Get();
    }

    const float* f = (const float*)ptr;
    const uint8_t* b8 = (const uint8_t*)ptr;
    std::string fs;
    int nf = std::min(len / 4, 12);
    for (int i = 0; i < nf; ++i) {
        char t[32];
        snprintf(t, sizeof(t), "%g ", (double)f[i]);
        fs += t;
    }
    std::string hs;
    int nh = std::min(len, 16);
    for (int i = 0; i < nh; ++i) {
        char t[8];
        snprintf(t, sizeof(t), "%02X ", b8[i]);
        hs += t;
    }
    dbgLog("rbBuf[%s] off=%lld len=%d heap=%d floats=[%s] hex=[%s]",
        tag, offset, len, (int)buf->heapType, fs.c_str(), hs.c_str());
    unmapRes->Unmap(0, nullptr);
}

// 枚举所有 D3D12 支持的适配器，返回 JSON 字符串
std::string enumerateAdaptersJson() {
    std::string result = "[";
    bool first = true;
    try {
        ComPtr<IDXGIFactory4> factory;
        if (FAILED(CreateDXGIFactory1(IID_PPV_ARGS(&factory)))) {
            return "[{\"error\":\"CreateDXGIFactory1 failed\"}]";
        }
        for (UINT i = 0; ; ++i) {
            ComPtr<IDXGIAdapter> adapter;
            if (FAILED(factory->EnumAdapters(i, &adapter))) break;
            DXGI_ADAPTER_DESC desc{};
            HRESULT hr = adapter->GetDesc(&desc);
            if (FAILED(hr)) continue;
            // 只返回支持 D3D12 的适配器
            ComPtr<ID3D12Device> probe;
            hr = D3D12CreateDevice(adapter.Get(), D3D_FEATURE_LEVEL_12_0,
                IID_PPV_ARGS(&probe));
            if (FAILED(hr)) continue;
            if (!first) result += ",";
            first = false;
            char nameBuf[256] = {};
            WideCharToMultiByte(CP_UTF8, 0, desc.Description, -1,
                nameBuf, sizeof(nameBuf), nullptr, nullptr);
            long long vramGb = (long long)(desc.DedicatedVideoMemory / (1024LL * 1024 * 1024));
            result += "{\"name\":\"";
            result += nameBuf;
            result += "\",\"luid\":\"";
            char luidBuf[32];
            snprintf(luidBuf, sizeof(luidBuf), "%08X%08X",
                desc.AdapterLuid.LowPart, desc.AdapterLuid.HighPart);
            result += luidBuf;
            result += "\",\"vid\":0x";
            char vidBuf[16];
            snprintf(vidBuf, sizeof(vidBuf), "%08X", desc.VendorId);
            result += vidBuf;
            result += "\",\"did\":0x";
            char didBuf[16];
            snprintf(didBuf, sizeof(didBuf), "%08X", desc.DeviceId);
            result += didBuf;
            result += "\",\"vram_gb\":";
            result += std::to_string(vramGb);
            result += "}";
        }
    } catch (...) {
        return "[{\"error\":\"exception during enumeration\"}]";
    }
    result += "]";
    return result;
}

// ---------------------------------------------------------------------------
// P22: Blit 管线（全屏四边形，绕过 CopyTextureRegion 格式不兼容）
// ---------------------------------------------------------------------------
namespace {

// 上采样全局配置（由 Java 侧 dx12SetUpscaleParams 写入，渲染线程读取）。
static int gBlitUpscaleMode = 0;
static float gBlitUpscaleSharpness = 0.0f;

// blit / HUD / HDR10 的 HLSL 源在 dx12_blit_shaders.h（off-box harness 也编译它，
// 保证测试跑的就是出货着色器）。

}  // namespace

void setBlitUpscaleParams(int mode, float sharpness) {
    gBlitUpscaleMode = mode == 1 ? 1 : 0;
    gBlitUpscaleSharpness = sharpness < 0.0f ? 0.0f : (sharpness > 1.0f ? 1.0f : sharpness);
}

void getBlitUpscaleParams(int& mode, float& sharpness) {
    mode = gBlitUpscaleMode;
    sharpness = gBlitUpscaleSharpness;
}

void initBlitPipeline(std::string& err) {
    if (!ensureDevice(err)) return;
    if (gCtx.blitPipeline) return;  // 已初始化

    auto bp = std::make_unique<BlitPipeline>();

    ComPtr<ID3D12RootSignature> rootSig;
    {
        // 单个 descriptor table：SRV(t0) + static sampler(s0)
        D3D12_DESCRIPTOR_RANGE srvRange{};
        srvRange.RangeType = D3D12_DESCRIPTOR_RANGE_TYPE_SRV;
        srvRange.NumDescriptors = 1;
        srvRange.BaseShaderRegister = 0;
        srvRange.RegisterSpace = 0;
        srvRange.OffsetInDescriptorsFromTableStart = D3D12_DESCRIPTOR_RANGE_OFFSET_APPEND;

        D3D12_DESCRIPTOR_RANGE ranges[] = { srvRange };

        D3D12_ROOT_DESCRIPTOR_TABLE table{};
        table.NumDescriptorRanges = 1;
        table.pDescriptorRanges = ranges;

        D3D12_ROOT_PARAMETER params[3] = {};
        params[0].ParameterType = D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE;
        params[0].DescriptorTable = table;
        params[0].ShaderVisibility = D3D12_SHADER_VISIBILITY_PIXEL;

        // b0：锐化上采样参数（sharpness, texelSize.xy, pad）
        params[1].ParameterType = D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS;
        params[1].Constants.ShaderRegister = 0;
        params[1].Constants.RegisterSpace = 0;
        params[1].Constants.Num32BitValues = 4;
        params[1].ShaderVisibility = D3D12_SHADER_VISIBILITY_PIXEL;

        // b1：HDR10 参数（paperWhiteNits, displayPeakNits, hdrEnabled, pad）。
        // 只有 HDR PS 变体声明它；SDR 变体不受影响。
        params[2].ParameterType = D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS;
        params[2].Constants.ShaderRegister = 1;
        params[2].Constants.RegisterSpace = 0;
        params[2].Constants.Num32BitValues = 4;
        params[2].ShaderVisibility = D3D12_SHADER_VISIBILITY_PIXEL;

        D3D12_STATIC_SAMPLER_DESC staticSam{};
        staticSam.Filter = D3D12_FILTER_MIN_MAG_MIP_LINEAR;
        staticSam.AddressU = D3D12_TEXTURE_ADDRESS_MODE_CLAMP;
        staticSam.AddressV = D3D12_TEXTURE_ADDRESS_MODE_CLAMP;
        staticSam.AddressW = D3D12_TEXTURE_ADDRESS_MODE_CLAMP;
        staticSam.MipLODBias = 0.0f;
        staticSam.MaxAnisotropy = 1;
        staticSam.ComparisonFunc = D3D12_COMPARISON_FUNC_NEVER;
        staticSam.BorderColor = D3D12_STATIC_BORDER_COLOR_OPAQUE_BLACK;
        staticSam.MinLOD = 0.0f;
        staticSam.MaxLOD = D3D12_FLOAT32_MAX;
        staticSam.ShaderRegister = 0;
        staticSam.RegisterSpace = 0;
        staticSam.ShaderVisibility = D3D12_SHADER_VISIBILITY_PIXEL;

        D3D12_ROOT_SIGNATURE_DESC rsDesc{};
        rsDesc.NumParameters = 3;
        rsDesc.pParameters = params;
        rsDesc.NumStaticSamplers = 1;
        rsDesc.pStaticSamplers = &staticSam;
        rsDesc.Flags = D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT;

        ComPtr<ID3DBlob> rsBlob, rsErr;
        HRESULT hr = D3D12SerializeRootSignature(&rsDesc, D3D_ROOT_SIGNATURE_VERSION_1_0,
            &rsBlob, &rsErr);
        if (FAILED(hr)) {
            err = "initBlitPipeline: SerializeRootSignature hr=0x" + hrText(hr);
            return;
        }
        hr = gCtx.device->CreateRootSignature(0, rsBlob->GetBufferPointer(),
            rsBlob->GetBufferSize(), IID_PPV_ARGS(&rootSig));
        if (FAILED(hr)) {
            err = "initBlitPipeline: CreateRootSignature hr=0x" + hrText(hr);
            return;
        }
    }

    // 编译 VS / PS（双线性 + 锐化 + HUD 覆盖三个 SDR 变体，
    // 以及同样三个 HDR10 变体：PQ 输出到 R10G10B10A2_UNORM）
    ComPtr<ID3DBlob> vsBlob, psBlob, sharpenBlob, hudBlob;
    std::vector<uint8_t> vsBytes(kBlitVS, kBlitVS + sizeof(kBlitVS));
    std::vector<uint8_t> psBytes(kBlitPS, kBlitPS + sizeof(kBlitPS));
    std::vector<uint8_t> sharpenBytes(kBlitSharpenPS, kBlitSharpenPS + sizeof(kBlitSharpenPS));
    std::vector<uint8_t> hudBytes(kBlitHudPS, kBlitHudPS + sizeof(kBlitHudPS));
    if (!compileShaderBytecode(vsBytes, "blit_vs", "vs_5_1", vsBlob, err)) return;
    if (!compileShaderBytecode(psBytes, "blit_ps", "ps_5_1", psBlob, err)) return;
    if (!compileShaderBytecode(sharpenBytes, "blit_sharpen_ps", "ps_5_1", sharpenBlob, err)) return;
    if (!compileShaderBytecode(hudBytes, "blit_hud_ps", "ps_5_1", hudBlob, err)) return;

    const std::string prelude(kHdrPrelude);
    const std::string hdrSrc = prelude + kBlitHdrBody;
    const std::string hdrSharpenSrc = prelude + kBlitHdrSharpenBody;
    const std::string hdrHudSrc = prelude + kBlitHdrHudBody;
    auto toBytes = [](const std::string& s) {
        return std::vector<uint8_t>(s.data(), s.data() + s.size() + 1);
    };
    std::vector<uint8_t> hdrBytes = toBytes(hdrSrc);
    std::vector<uint8_t> hdrSharpenBytes = toBytes(hdrSharpenSrc);
    std::vector<uint8_t> hdrHudBytes = toBytes(hdrHudSrc);
    ComPtr<ID3DBlob> hdrBlob, hdrSharpenBlob, hdrHudBlob;
    if (!compileShaderBytecode(hdrBytes, "blit_hdr_ps", "ps_5_1", hdrBlob, err)) return;
    if (!compileShaderBytecode(hdrSharpenBytes, "blit_hdr_sharpen_ps", "ps_5_1",
            hdrSharpenBlob, err)) return;
    if (!compileShaderBytecode(hdrHudBytes, "blit_hdr_hud_ps", "ps_5_1",
            hdrHudBlob, err)) return;

    // 创建 PSO（同一份状态，仅 PS / 混合状态 / RTV 格式不同）
    ComPtr<ID3D12PipelineState> pso;
    ComPtr<ID3D12PipelineState> psoSharpen;
    ComPtr<ID3D12PipelineState> psoHud;
    ComPtr<ID3D12PipelineState> psoHdr;
    ComPtr<ID3D12PipelineState> psoHdrSharpen;
    ComPtr<ID3D12PipelineState> psoHdrHud;
    auto createBlitPso = [&](ID3DBlob* ps, const char* label, bool blend,
                             DXGI_FORMAT rtvFormat,
                             ComPtr<ID3D12PipelineState>& out) -> bool {
        D3D12_INPUT_ELEMENT_DESC ie[2] = {};
        ie[0].SemanticName = "POSITION";
        ie[0].SemanticIndex = 0;
        ie[0].Format = DXGI_FORMAT_R32G32_FLOAT;
        ie[0].InputSlot = 0;
        ie[0].AlignedByteOffset = 0;
        ie[0].InputSlotClass = D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA;
        ie[0].InstanceDataStepRate = 0;

        ie[1].SemanticName = "TEXCOORD";
        ie[1].SemanticIndex = 0;
        ie[1].Format = DXGI_FORMAT_R32G32_FLOAT;
        ie[1].InputSlot = 0;
        ie[1].AlignedByteOffset = 8;
        ie[1].InputSlotClass = D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA;
        ie[1].InstanceDataStepRate = 0;

        D3D12_RENDER_TARGET_BLEND_DESC rtBlend{};
        rtBlend.BlendEnable = blend ? TRUE : FALSE;
        rtBlend.LogicOpEnable = FALSE;
        // HUD 覆盖：GUI 颜色已是预乘 alpha，用 over(ONE, INV_SRC_ALPHA)。
        rtBlend.SrcBlend = D3D12_BLEND_ONE;
        rtBlend.DestBlend = blend ? D3D12_BLEND_INV_SRC_ALPHA : D3D12_BLEND_ZERO;
        rtBlend.BlendOp = D3D12_BLEND_OP_ADD;
        rtBlend.SrcBlendAlpha = D3D12_BLEND_ONE;
        rtBlend.DestBlendAlpha = blend ? D3D12_BLEND_INV_SRC_ALPHA : D3D12_BLEND_ZERO;
        rtBlend.BlendOpAlpha = D3D12_BLEND_OP_ADD;
        rtBlend.LogicOp = D3D12_LOGIC_OP_NOOP;
        rtBlend.RenderTargetWriteMask = D3D12_COLOR_WRITE_ENABLE_ALL;

        D3D12_BLEND_DESC blendDesc{};
        blendDesc.AlphaToCoverageEnable = FALSE;
        blendDesc.IndependentBlendEnable = FALSE;
        blendDesc.RenderTarget[0] = rtBlend;

        D3D12_RASTERIZER_DESC rasterDesc{};
        rasterDesc.FillMode = D3D12_FILL_MODE_SOLID;
        rasterDesc.CullMode = D3D12_CULL_MODE_NONE;   // 全屏 quad，无背面剔除
        rasterDesc.FrontCounterClockwise = FALSE;
        rasterDesc.DepthBias = D3D12_DEFAULT_DEPTH_BIAS;
        rasterDesc.DepthBiasClamp = D3D12_DEFAULT_DEPTH_BIAS_CLAMP;
        rasterDesc.SlopeScaledDepthBias = D3D12_DEFAULT_SLOPE_SCALED_DEPTH_BIAS;
        rasterDesc.DepthClipEnable = TRUE;
        rasterDesc.MultisampleEnable = FALSE;
        rasterDesc.AntialiasedLineEnable = FALSE;

        D3D12_DEPTH_STENCIL_DESC dsDesc{};
        dsDesc.DepthEnable = FALSE;
        dsDesc.DepthWriteMask = D3D12_DEPTH_WRITE_MASK_ZERO;
        dsDesc.StencilEnable = FALSE;

        D3D12_GRAPHICS_PIPELINE_STATE_DESC psoDesc{};
        psoDesc.pRootSignature = rootSig.Get();
        psoDesc.VS = { vsBlob->GetBufferPointer(), vsBlob->GetBufferSize() };
        psoDesc.PS = { ps->GetBufferPointer(), ps->GetBufferSize() };
        psoDesc.InputLayout = { ie, 2 };
        psoDesc.PrimitiveTopologyType = D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE;
        psoDesc.NumRenderTargets = 1;
        psoDesc.RTVFormats[0] = rtvFormat;   // SDR = R8G8B8A8_UNORM, HDR10 = R10G10B10A2_UNORM
        psoDesc.DSVFormat = DXGI_FORMAT_UNKNOWN;
        psoDesc.SampleDesc.Count = 1;
        psoDesc.SampleMask = UINT_MAX;   // P25 fix：漏设 SampleMask → 0 → sample-mask 测试
                                          // 丢弃所有片元（dx12-native.log 632 行 WARNING）
        psoDesc.BlendState = blendDesc;
        psoDesc.RasterizerState = rasterDesc;
        psoDesc.DepthStencilState = dsDesc;
        psoDesc.Flags = D3D12_PIPELINE_STATE_FLAGS(0);

        HRESULT hr = gCtx.device->CreateGraphicsPipelineState(&psoDesc,
            IID_PPV_ARGS(&out));
        if (FAILED(hr)) {
            err = std::string("initBlitPipeline: CreateGraphicsPipelineState(") + label
                + ") hr=0x" + hrText(hr);
            return false;
        }
        return true;
    };
    if (!createBlitPso(psBlob.Get(), "linear", false, DXGI_FORMAT_R8G8B8A8_UNORM, pso)) return;
    if (!createBlitPso(sharpenBlob.Get(), "sharpen", false, DXGI_FORMAT_R8G8B8A8_UNORM,
            psoSharpen)) return;
    if (!createBlitPso(hudBlob.Get(), "hud", true, DXGI_FORMAT_R8G8B8A8_UNORM, psoHud)) return;
    if (!createBlitPso(hdrBlob.Get(), "hdr", false, DXGI_FORMAT_R10G10B10A2_UNORM,
            psoHdr)) return;
    if (!createBlitPso(hdrSharpenBlob.Get(), "hdr-sharpen", false,
            DXGI_FORMAT_R10G10B10A2_UNORM, psoHdrSharpen)) return;
    if (!createBlitPso(hdrHudBlob.Get(), "hdr-hud", true,
            DXGI_FORMAT_R10G10B10A2_UNORM, psoHdrHud)) return;

    // 顶点缓冲：4 顶点，R32G32(position) + R32G32(texcoord)，upload heap
    {
        struct Vertex { float x, y; float u, v; };
        Vertex verts[4] = {
            {-1.0f, -1.0f, 0.0f, 1.0f},   // bottom-left
            { 1.0f, -1.0f, 1.0f, 1.0f},   // bottom-right
            {-1.0f,  1.0f, 0.0f, 0.0f},   // top-left
            { 1.0f,  1.0f, 1.0f, 0.0f},   // top-right
        };
        D3D12_HEAP_PROPERTIES hp{};
        hp.Type = D3D12_HEAP_TYPE_UPLOAD;
        hp.CPUPageProperty = D3D12_CPU_PAGE_PROPERTY_UNKNOWN;
        hp.MemoryPoolPreference = D3D12_MEMORY_POOL_UNKNOWN;
        D3D12_RESOURCE_DESC rd{};
        rd.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER;
        rd.Width = sizeof(verts);
        rd.Height = 1;
        rd.DepthOrArraySize = 1;
        rd.MipLevels = 1;
        rd.SampleDesc.Count = 1;
        rd.Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR;
        rd.Flags = D3D12_RESOURCE_FLAG_NONE;
        HRESULT hr = gCtx.device->CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE,
            &rd, D3D12_RESOURCE_STATE_GENERIC_READ, nullptr,
            IID_PPV_ARGS(&bp->vertBuf));
        if (FAILED(hr)) { err = "initBlitPipeline: vertBuf create hr=0x" + hrText(hr); return; }
        void* p = nullptr;
        hr = bp->vertBuf->Map(0, nullptr, &p);
        if (SUCCEEDED(hr) && p) {
            std::memcpy(p, verts, sizeof(verts));
            bp->vertBuf->Unmap(0, nullptr);
        }
        bp->vbView.BufferLocation = bp->vertBuf->GetGPUVirtualAddress();
        bp->vbView.SizeInBytes = sizeof(verts);
        bp->vbView.StrideInBytes = sizeof(Vertex);
    }

    // 索引缓冲：2 个三角形（顺时针，CullMode=NONE，顺序无关）
    {
        uint16_t idxs[6] = {0, 1, 2, 1, 3, 2};
        D3D12_HEAP_PROPERTIES hp{};
        hp.Type = D3D12_HEAP_TYPE_UPLOAD;
        D3D12_RESOURCE_DESC rd{};
        rd.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER;
        rd.Width = sizeof(idxs);
        rd.Height = 1; rd.DepthOrArraySize = 1; rd.MipLevels = 1;
        rd.SampleDesc.Count = 1; rd.Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR;
        rd.Flags = D3D12_RESOURCE_FLAG_NONE;
        HRESULT hr = gCtx.device->CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE,
            &rd, D3D12_RESOURCE_STATE_GENERIC_READ, nullptr,
            IID_PPV_ARGS(&bp->idxBuf));
        if (FAILED(hr)) { err = "initBlitPipeline: idxBuf create hr=0x" + hrText(hr); return; }
        void* p = nullptr;
        hr = bp->idxBuf->Map(0, nullptr, &p);
        if (SUCCEEDED(hr) && p) {
            std::memcpy(p, idxs, sizeof(idxs));
            bp->idxBuf->Unmap(0, nullptr);
        }
        bp->ibView.BufferLocation = bp->idxBuf->GetGPUVirtualAddress();
        bp->ibView.SizeInBytes = sizeof(idxs);
        bp->ibView.Format = DXGI_FORMAT_R16_UINT;
    }

    bp->rootSig = rootSig;
    bp->pso = pso;
    bp->psoSharpen = psoSharpen;
    bp->psoHud = psoHud;
    bp->psoHdr = psoHdr;
    bp->psoHdrSharpen = psoHdrSharpen;
    bp->psoHdrHud = psoHdrHud;
    gCtx.blitPipeline = std::move(bp);
    dbgLog("initBlitPipeline: done rootSig=%p pso=%p psoSharpen=%p psoHud=%p "
           "psoHdr=%p psoHdrSharpen=%p psoHdrHud=%p",
        (void*)rootSig.Get(), (void*)pso.Get(), (void*)psoSharpen.Get(),
        (void*)psoHud.Get(), (void*)psoHdr.Get(), (void*)psoHdrSharpen.Get(),
        (void*)psoHdrHud.Get());
}

void setBlitHdrParams(ID3D12GraphicsCommandList* cmd) {
    if (!cmd) return;
    const float params[4] = {
        (float)hdrPaperWhiteNits(),
        hdrDisplayPeakNits(),
        hdrRequested() ? 1.0f : 0.0f,
        0.0f,
    };
    // 根参数 2 = b1（见 initBlitPipeline 的根签名）。
    cmd->SetGraphicsRoot32BitConstants(2, 4, params, 0);
}

const BlitPipeline* getBlitPipeline() {
    return gCtx.blitPipeline.get();
}

bool blitBindSourceTexture(CommandContext* ctx, Dx12Object* srcTex,
    ID3D12GraphicsCommandList* cmd, std::string& err) {
    if (!srcTex || !srcTex->resource) {
        err = "blitBindSourceTexture: null or invalid srcTex";
        return false;
    }
    // 源纹理过渡到 PIXEL_SHADER_RESOURCE（采样必需）。
    transitionTextureTo(ctx, srcTex,
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
        | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE);
    return blitBindRawTextureSRV(ctx, srcTex->resource.Get(), cmd, err);
}

bool blitBindRawTextureSRV(CommandContext* ctx, ID3D12Resource* res,
    ID3D12GraphicsCommandList* cmd, std::string& err) {
    if (!ctx || !res) {
        err = "blitBindRawTextureSRV: null ctx/resource";
        return false;
    }
    // P24 fix（黑屏根因之一）：SRV 必须写入命令列表当前设置的堆。
    // 此前在 srvHeap 分配 SRV 并直接 SetGraphicsRootDescriptorTable，但
    // beginCommandList 只 SetDescriptorHeaps({drawHeap}) → 每帧验证错误
    // "descriptor heap containing handle is different from currently set
    // descriptor heap"（dx12-native.log 658 行），根表绑定无效。
    // 改为复用 pushDescriptors 的机制：把 SRV 写到本帧 drawHeap 瞬态槽位，
    // root table 绑定该槽位的 GPU 句柄（与命令列表当前堆一致）。
    if (ctx->nextDrawSlot + 1 > syncRingCapacity()) {
        err = "blitBindRawTextureSRV: draw descriptor heap exhausted for this frame";
        return false;
    }
    // D3D12 要求根描述符表里的句柄属于**当前绑定**的堆；否则绑定非法
    // （调试层: "descriptor heap containing handle is different from currently
    // set descriptor heap"，见下方 P24 注释）。ffxDispatch(NGX/FFX) 会把自己的
    // 堆留在命令列表上，而本函数此前无条件假设 drawHeap 仍绑定着。把绑定做成
    // 函数自身的不变式：重复设置同一个堆是允许的、开销可忽略。
    if (!gCtx.drawHeap) {
        err = "blitBindRawTextureSRV: draw descriptor heap not initialized";
        return false;
    }
    {
        ID3D12DescriptorHeap* heaps[] = { gCtx.drawHeap.Get() };
        cmd->SetDescriptorHeaps(1, heaps);
    }
    SIZE_T base = (SIZE_T)(ctx->drawHeapSlotBase + ctx->nextDrawSlot) * gCtx.drawInc;
    D3D12_CPU_DESCRIPTOR_HANDLE srvCpu = gCtx.drawHeap->GetCPUDescriptorHandleForHeapStart();
    srvCpu.ptr += base;
    ctx->nextDrawSlot += 1;

    DXGI_FORMAT viewFmt = res->GetDesc().Format;
    switch (viewFmt) {
        case DXGI_FORMAT_D32_FLOAT:            viewFmt = DXGI_FORMAT_R32_FLOAT; break;
        case DXGI_FORMAT_D16_UNORM:            viewFmt = DXGI_FORMAT_R16_UNORM; break;
        default: break;
    }
    D3D12_SHADER_RESOURCE_VIEW_DESC srvDesc{};
    srvDesc.Format = viewFmt;
    srvDesc.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
    srvDesc.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE2D;
    srvDesc.Texture2D.MipLevels = 1;
    srvDesc.Texture2D.MostDetailedMip = 0;
    gCtx.device->CreateShaderResourceView(res, &srvDesc, srvCpu);

    // 绑定根描述符表（表 0 = blit 的 SRV；drawHeap 已是命令列表当前设置的堆）。
    D3D12_GPU_DESCRIPTOR_HANDLE srvGpu = gCtx.drawHeap->GetGPUDescriptorHandleForHeapStart();
    srvGpu.ptr += base;
    cmd->SetGraphicsRootDescriptorTable(0, srvGpu);
    // 逐帧诊断（每帧 1 次 stderr+文件 flush）→ DEBUG，需 DX12_LOG_VERBOSE=1 才输出。
    dbgLogDebug("blitBindRawTextureSRV: drawHeapSlotBase=%u nextDrawSlot=%u srvGpu=%llx",
        ctx->drawHeapSlotBase, ctx->nextDrawSlot, (unsigned long long)srvGpu.ptr);
    return true;
}

// ---------------------------------------------------------------------------
// 图形增强：帧生成（自研帧间线性插值，非 NVIDIA DLSS-G）
// ---------------------------------------------------------------------------
//
// 原理：显卡每渲染一帧真实画面并 present 之后，再额外 present 一张由
// 「上一真实帧」与「当前真实帧」按权重混合出的插值帧，使显示器收到的帧数翻倍。
// DLSS-G 需要引擎提供运动矢量 + jitter 并由光流网络做像素级重投影；本模组没有
// 这些输入，因此这里是纯屏幕空间的线性插值：快速运动时会出现轻微重影，
// 插值权重可在视频设置中调节。
//
// 全部历史帧状态都只在渲染线程内维护（避免跨线程索引竞争）：
//   1. CopyResource: 真实 backbuffer → hist[write]
//   2. 全屏 quad 绘制 lerp(hist[read], hist[write], weight) → 新 backbuffer
//   3. present 新 backbuffer
namespace {

// frame-gen PS 源在 dx12_blit_shaders.h（harness 也编译它）。

struct FrameGenResources {
    bool ready = false;
    UINT width = 0;
    UINT height = 0;
    DXGI_FORMAT format = DXGI_FORMAT_R8G8B8A8_UNORM;
    DXGI_FORMAT psoFormat = DXGI_FORMAT_UNKNOWN;       // pipeline 绑定的 RTV 格式（SDR/HDR 不同）
    ComPtr<ID3D12Resource> histTex[2];                 // 历史真实帧（backbuffer 尺寸）
    ComPtr<ID3D12DescriptorHeap> srvHeap;              // 2 个 SRV 槽位（shader visible）
    D3D12_CPU_DESCRIPTOR_HANDLE srvCpu[2]{};
    D3D12_GPU_DESCRIPTOR_HANDLE srvGpu[2]{};
    int writeIndex = 0;                                // 下一帧写入的 hist 下标
    int filledIndex = 0;                               // 本帧已捕获的 hist 下标（= 当前真实帧）
    bool haveHistory = false;                          // 是否已有一帧可供插值
    UINT64 realFrameCounter = 0;                       // 真实帧序号（每帧递增）
    UINT64 histFrameCounter = 0;                       // 最后一次成功捕获时的帧序号
    ComPtr<ID3D12RootSignature> rootSig;
    ComPtr<ID3D12PipelineState> pso;
    CommandContext* ctx = nullptr;                     // 帧生成专用命令上下文
};

static FrameGenResources gFrameGen;
static int gFrameGenMode = 0;
static float gFrameGenWeight = 0.5f;

// 释放历史纹理与 SRV 堆（先等 GPU 完成上一笔帧生成提交，避免 use-after-free）。
void fgReleaseHistory() {
    if (gFrameGen.ctx && gFrameGen.ctx->fenceValue > 0) {
        std::string e;
        if (!waitForFenceValue(gFrameGen.ctx, gFrameGen.ctx->fenceValue,
                5'000'000'000ULL, e)) {
            dbgLog("frameGen: wait before release FAILED: %s", e.c_str());
        }
    }
    gFrameGen.histTex[0].Reset();
    gFrameGen.histTex[1].Reset();
    gFrameGen.srvHeap.Reset();
    gFrameGen.width = 0;
    gFrameGen.height = 0;
    gFrameGen.ready = false;
    gFrameGen.haveHistory = false;
    gFrameGen.writeIndex = 0;
    gFrameGen.filledIndex = 0;
}

// 根签名：table(SRV t0,t1) + b0(4 x 32bit) + static sampler s0。
bool fgCreatePipeline(DXGI_FORMAT rtFormat, std::string& err) {
    D3D12_DESCRIPTOR_RANGE srvRange{};
    srvRange.RangeType = D3D12_DESCRIPTOR_RANGE_TYPE_SRV;
    srvRange.NumDescriptors = 2;                       // t0 = prev, t1 = cur
    srvRange.BaseShaderRegister = 0;
    srvRange.RegisterSpace = 0;
    srvRange.OffsetInDescriptorsFromTableStart = D3D12_DESCRIPTOR_RANGE_OFFSET_APPEND;

    D3D12_ROOT_DESCRIPTOR_TABLE table{};
    table.NumDescriptorRanges = 1;
    table.pDescriptorRanges = &srvRange;

    D3D12_ROOT_PARAMETER params[2] = {};
    params[0].ParameterType = D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE;
    params[0].DescriptorTable = table;
    params[0].ShaderVisibility = D3D12_SHADER_VISIBILITY_PIXEL;
    params[1].ParameterType = D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS;
    params[1].Constants.ShaderRegister = 0;
    params[1].Constants.RegisterSpace = 0;
    params[1].Constants.Num32BitValues = 4;
    params[1].ShaderVisibility = D3D12_SHADER_VISIBILITY_PIXEL;

    D3D12_STATIC_SAMPLER_DESC staticSam{};
    staticSam.Filter = D3D12_FILTER_MIN_MAG_MIP_LINEAR;
    staticSam.AddressU = D3D12_TEXTURE_ADDRESS_MODE_CLAMP;
    staticSam.AddressV = D3D12_TEXTURE_ADDRESS_MODE_CLAMP;
    staticSam.AddressW = D3D12_TEXTURE_ADDRESS_MODE_CLAMP;
    staticSam.MipLODBias = 0.0f;
    staticSam.MaxAnisotropy = 1;
    staticSam.ComparisonFunc = D3D12_COMPARISON_FUNC_NEVER;
    staticSam.BorderColor = D3D12_STATIC_BORDER_COLOR_OPAQUE_BLACK;
    staticSam.MinLOD = 0.0f;
    staticSam.MaxLOD = D3D12_FLOAT32_MAX;
    staticSam.ShaderRegister = 0;
    staticSam.RegisterSpace = 0;
    staticSam.ShaderVisibility = D3D12_SHADER_VISIBILITY_PIXEL;

    D3D12_ROOT_SIGNATURE_DESC rsDesc{};
    rsDesc.NumParameters = 2;
    rsDesc.pParameters = params;
    rsDesc.NumStaticSamplers = 1;
    rsDesc.pStaticSamplers = &staticSam;
    rsDesc.Flags = D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT;

    ComPtr<ID3DBlob> rsBlob, rsErr;
    HRESULT hr = D3D12SerializeRootSignature(&rsDesc, D3D_ROOT_SIGNATURE_VERSION_1_0,
        &rsBlob, &rsErr);
    if (FAILED(hr)) {
        err = "frameGen: SerializeRootSignature hr=0x" + hrText(hr);
        return false;
    }
    hr = gCtx.device->CreateRootSignature(0, rsBlob->GetBufferPointer(),
        rsBlob->GetBufferSize(), IID_PPV_ARGS(&gFrameGen.rootSig));
    if (FAILED(hr)) {
        err = "frameGen: CreateRootSignature hr=0x" + hrText(hr);
        return false;
    }

    // VS 复用 blit 的顶点输入布局（POSITION + TEXCOORD，即 kBlitVS）。
    // HDR10：backbuffer 是 10-bit PQ 时用线性光混合的变体（kFrameGenHdrPS）。
    const bool hdrTarget = (rtFormat == DXGI_FORMAT_R10G10B10A2_UNORM);
    const char* fgPsSrc = hdrTarget ? kFrameGenHdrPS : kFrameGenPS;
    std::vector<uint8_t> vsBytes(kBlitVS, kBlitVS + sizeof(kBlitVS));
    std::vector<uint8_t> psBytes(fgPsSrc, fgPsSrc + std::strlen(fgPsSrc) + 1);
    ComPtr<ID3DBlob> vsBlob, psBlob;
    if (!compileShaderBytecode(vsBytes, "framegen_vs", "vs_5_1", vsBlob, err)) return false;
    if (!compileShaderBytecode(psBytes, "framegen_ps", "ps_5_1", psBlob, err)) return false;
    dbgLogInfo("frameGen: pipeline rtFmt=%d (%s blend)", (int)rtFormat,
        hdrTarget ? "PQ linear-light" : "display-space");

    D3D12_INPUT_ELEMENT_DESC ie[2] = {};
    ie[0].SemanticName = "POSITION";
    ie[0].Format = DXGI_FORMAT_R32G32_FLOAT;
    ie[0].InputSlot = 0;
    ie[0].AlignedByteOffset = 0;
    ie[0].InputSlotClass = D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA;
    ie[1].SemanticName = "TEXCOORD";
    ie[1].Format = DXGI_FORMAT_R32G32_FLOAT;
    ie[1].InputSlot = 0;
    ie[1].AlignedByteOffset = 8;
    ie[1].InputSlotClass = D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA;

    D3D12_RENDER_TARGET_BLEND_DESC rtBlend{};
    rtBlend.BlendEnable = FALSE;
    rtBlend.LogicOpEnable = FALSE;
    rtBlend.SrcBlend = D3D12_BLEND_ONE;
    rtBlend.DestBlend = D3D12_BLEND_ZERO;
    rtBlend.BlendOp = D3D12_BLEND_OP_ADD;
    rtBlend.SrcBlendAlpha = D3D12_BLEND_ONE;
    rtBlend.DestBlendAlpha = D3D12_BLEND_ZERO;
    rtBlend.BlendOpAlpha = D3D12_BLEND_OP_ADD;
    rtBlend.LogicOp = D3D12_LOGIC_OP_NOOP;
    rtBlend.RenderTargetWriteMask = D3D12_COLOR_WRITE_ENABLE_ALL;

    D3D12_BLEND_DESC blendDesc{};
    blendDesc.AlphaToCoverageEnable = FALSE;
    blendDesc.IndependentBlendEnable = FALSE;
    blendDesc.RenderTarget[0] = rtBlend;

    D3D12_RASTERIZER_DESC rasterDesc{};
    rasterDesc.FillMode = D3D12_FILL_MODE_SOLID;
    rasterDesc.CullMode = D3D12_CULL_MODE_NONE;
    rasterDesc.FrontCounterClockwise = FALSE;
    rasterDesc.DepthBias = D3D12_DEFAULT_DEPTH_BIAS;
    rasterDesc.DepthBiasClamp = D3D12_DEFAULT_DEPTH_BIAS_CLAMP;
    rasterDesc.SlopeScaledDepthBias = D3D12_DEFAULT_SLOPE_SCALED_DEPTH_BIAS;
    rasterDesc.DepthClipEnable = TRUE;
    rasterDesc.MultisampleEnable = FALSE;
    rasterDesc.AntialiasedLineEnable = FALSE;

    D3D12_DEPTH_STENCIL_DESC dsDesc{};
    dsDesc.DepthEnable = FALSE;
    dsDesc.DepthWriteMask = D3D12_DEPTH_WRITE_MASK_ZERO;
    dsDesc.StencilEnable = FALSE;

    D3D12_GRAPHICS_PIPELINE_STATE_DESC psoDesc{};
    psoDesc.pRootSignature = gFrameGen.rootSig.Get();
    psoDesc.VS = { vsBlob->GetBufferPointer(), vsBlob->GetBufferSize() };
    psoDesc.PS = { psBlob->GetBufferPointer(), psBlob->GetBufferSize() };
    psoDesc.InputLayout = { ie, 2 };
    psoDesc.PrimitiveTopologyType = D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE;
    psoDesc.NumRenderTargets = 1;
    psoDesc.RTVFormats[0] = rtFormat;
    psoDesc.DSVFormat = DXGI_FORMAT_UNKNOWN;
    psoDesc.SampleDesc.Count = 1;
    psoDesc.SampleMask = UINT_MAX;
    psoDesc.BlendState = blendDesc;
    psoDesc.RasterizerState = rasterDesc;
    psoDesc.DepthStencilState = dsDesc;
    hr = gCtx.device->CreateGraphicsPipelineState(&psoDesc, IID_PPV_ARGS(&gFrameGen.pso));
    if (FAILED(hr)) {
        err = "frameGen: CreateGraphicsPipelineState hr=0x" + hrText(hr);
        return false;
    }
    gFrameGen.psoFormat = rtFormat;
    return true;
}

// 确保历史纹理 / SRV / 管线与当前 surface 尺寸一致（尺寸变化时重建）。
bool fgEnsure(Dx12Surface* s, std::string& err) {
    if (!gCtx.device) { err = "frameGen: device not initialized"; return false; }
    if (gFrameGen.ready && gFrameGen.width == s->width &&
        gFrameGen.height == s->height && gFrameGen.format == s->format) {
        return true;
    }
    fgReleaseHistory();

    for (int i = 0; i < 2; ++i) {
        D3D12_HEAP_PROPERTIES hp{};
        hp.Type = D3D12_HEAP_TYPE_DEFAULT;
        D3D12_RESOURCE_DESC rd{};
        rd.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE2D;
        rd.Width = s->width;
        rd.Height = s->height;
        rd.DepthOrArraySize = 1;
        rd.MipLevels = 1;
        rd.Format = s->format;
        rd.SampleDesc.Count = 1;
        rd.Flags = D3D12_RESOURCE_FLAG_NONE;
        HRESULT hr = gCtx.device->CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE,
            &rd, D3D12_RESOURCE_STATE_COMMON, nullptr,
            IID_PPV_ARGS(&gFrameGen.histTex[i]));
        if (FAILED(hr)) {
            err = "frameGen: create hist texture hr=0x" + hrText(hr);
            fgReleaseHistory();
            return false;
        }
    }

    D3D12_DESCRIPTOR_HEAP_DESC hd{};
    hd.Type = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
    hd.NumDescriptors = 2;
    hd.Flags = D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE;
    HRESULT hr = gCtx.device->CreateDescriptorHeap(&hd, IID_PPV_ARGS(&gFrameGen.srvHeap));
    if (FAILED(hr)) {
        err = "frameGen: create srv heap hr=0x" + hrText(hr);
        fgReleaseHistory();
        return false;
    }
    const UINT inc = gCtx.device->GetDescriptorHandleIncrementSize(
        D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
    gFrameGen.srvCpu[0] = gFrameGen.srvHeap->GetCPUDescriptorHandleForHeapStart();
    gFrameGen.srvCpu[1] = gFrameGen.srvCpu[0];
    gFrameGen.srvCpu[1].ptr += inc;
    gFrameGen.srvGpu[0] = gFrameGen.srvHeap->GetGPUDescriptorHandleForHeapStart();
    gFrameGen.srvGpu[1] = gFrameGen.srvGpu[0];
    gFrameGen.srvGpu[1].ptr += inc;

    // SRV 固定绑定 hist0→t0 / hist1→t1；插值方向由 weight 取 1-w 翻转，
    // 避免每帧改写描述符（描述符可能仍被 GPU 在飞）。
    D3D12_SHADER_RESOURCE_VIEW_DESC sd{};
    sd.Format = s->format;
    sd.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE2D;
    sd.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
    sd.Texture2D.MipLevels = 1;
    gCtx.device->CreateShaderResourceView(gFrameGen.histTex[0].Get(), &sd, gFrameGen.srvCpu[0]);
    gCtx.device->CreateShaderResourceView(gFrameGen.histTex[1].Get(), &sd, gFrameGen.srvCpu[1]);

    if (!gFrameGen.pso || gFrameGen.psoFormat != s->format) {
        if (!fgCreatePipeline(s->format, err)) { fgReleaseHistory(); return false; }
    }
    if (!gFrameGen.ctx) {
        gFrameGen.ctx = createCommandEncoder(err);
        if (!gFrameGen.ctx) { fgReleaseHistory(); return false; }
    }

    gFrameGen.width = s->width;
    gFrameGen.height = s->height;
    gFrameGen.format = s->format;
    gFrameGen.ready = true;
    gFrameGen.haveHistory = false;
    gFrameGen.writeIndex = 0;
    gFrameGen.filledIndex = 0;
    dbgLogInfo("frameGen: history ready %ux%u fmt=%d", s->width, s->height, (int)s->format);
    return true;
}

// 捕获本真实帧到 hist[write]。**必须在 present 之前调用**：Present 之后
// backbuffer 归 DXGI 所有，再读属于未定义行为。
// canInterp 输出「上一帧的历史是否仍然有效」——若帧生成刚被关闭过若干帧，
// 历史帧会过期，此时不插值（否则会出现跨越大段时间的诡异混合）。
bool fgCapture(Dx12Surface* s, bool& canInterp, std::string& err) {
    canInterp = false;
    CommandContext* ctx = gFrameGen.ctx;
    if (!ctx || !gFrameGen.ready) { err = "frameGen: not ready"; return false; }
    if (!s || s->currentImageIndex < 0 ||
        s->currentImageIndex >= (int)s->backBuffers.size()) {
        err = "frameGen: no acquired back buffer";
        return false;
    }
    ID3D12Resource* bb = s->backBuffers[(size_t)s->currentImageIndex].Get();
    ID3D12Resource* dst = gFrameGen.histTex[gFrameGen.writeIndex].Get();
    if (!bb || !dst) { err = "frameGen: null resource"; return false; }

    canInterp = gFrameGen.haveHistory &&
        (gFrameGen.realFrameCounter - gFrameGen.histFrameCounter == 1);

    if (!beginCommandList(ctx, err)) return false;
    ID3D12GraphicsCommandList* cmd = ctx->commandList;
    // PRESENT 与 COMMON 同为 0，backbuffer 的锚点统一用 COMMON。
    transitionTo(ctx, bb, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_SOURCE);
    transitionTo(ctx, dst, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST);
    cmd->CopyResource(dst, bb);
    transitionTo(ctx, dst, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON);
    transitionTo(ctx, bb, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON);
    if (submitCommandList(ctx, err) == 0) return false;

    gFrameGen.haveHistory = true;
    gFrameGen.histFrameCounter = gFrameGen.realFrameCounter;
    // 记录本帧落在哪个槽位，并翻转下一帧的写入槽位（无论插值帧是否绘制成功，
    // 历史槽位必须轮转，否则下一帧会把刚捕获的帧覆盖掉）。
    gFrameGen.filledIndex = gFrameGen.writeIndex;
    gFrameGen.writeIndex ^= 1;
    return true;
}

// 用新 acquire 的 backbuffer 绘制 prev/cur 的线性混合帧。
// 调用方负责在返回成功后调 presentSurface 并自行处理 present fence。
bool fgDraw(Dx12Surface* s, int& presentedIdx, std::string& err) {
    presentedIdx = -1;
    CommandContext* ctx = gFrameGen.ctx;
    if (!ctx || !gFrameGen.ready) { err = "frameGen: not ready"; return false; }

    // 复用 blit 管线的顶点/索引缓冲（全屏四边形）。
    initBlitPipeline(err);
    const BlitPipeline* bp = getBlitPipeline();
    if (!bp) { err = "frameGen: blit pipeline not ready"; return false; }

    if (!acquireSurfaceForFrameGen(s, err)) return false;
    const int idx = s->currentImageIndex;
    if (idx < 0 || idx >= (int)s->rtvHandles.size()) {
        err = "frameGen: bad back buffer index";
        return false;
    }
    ID3D12Resource* dst = s->backBuffers[(size_t)idx].Get();
    ID3D12Resource* prev = gFrameGen.histTex[gFrameGen.filledIndex ^ 1].Get();
    ID3D12Resource* cur = gFrameGen.histTex[gFrameGen.filledIndex].Get();
    const UINT w = s->width;
    const UINT h = s->height;

    if (!beginCommandList(ctx, err)) return false;
    ID3D12GraphicsCommandList* cmd = ctx->commandList;

    transitionTo(ctx, dst, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_RENDER_TARGET);
    transitionTo(ctx, prev, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE);
    transitionTo(ctx, cur, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE);

    // 帧生成使用独立描述符堆（2 个 SRV 槽位），块结束前不切回 drawHeap：
    // 本 list 只用这张堆，主渲染 list 下次 beginCommandList 会自行重置。
    ID3D12DescriptorHeap* heaps[] = { gFrameGen.srvHeap.Get() };
    cmd->SetDescriptorHeaps(1, heaps);
    cmd->SetGraphicsRootSignature(gFrameGen.rootSig.Get());
    cmd->SetPipelineState(gFrameGen.pso.Get());
    cmd->SetGraphicsRootDescriptorTable(0, gFrameGen.srvGpu[0]);
    // t0 固定 = hist0、t1 固定 = hist1；写入 hist0 时插值方向相反，
    // 用 1-weight 表达「从 hist1 走向 hist0」，避免每帧改写描述符。
    const float weight = (gFrameGen.filledIndex == 1)
        ? gFrameGenWeight : (1.0f - gFrameGenWeight);
    const float params[4] = { weight, 0.0f, 0.0f, 0.0f };
    cmd->SetGraphicsRoot32BitConstants(1, 4, params, 0);

    D3D12_CPU_DESCRIPTOR_HANDLE rtv = s->rtvHandles[(size_t)idx];
    cmd->OMSetRenderTargets(1, &rtv, FALSE, nullptr);
    D3D12_VIEWPORT vp{ 0.0f, 0.0f, (FLOAT)w, (FLOAT)h, 0.0f, 1.0f };
    D3D12_RECT rect{ 0, 0, (LONG)w, (LONG)h };
    cmd->RSSetViewports(1, &vp);
    cmd->RSSetScissorRects(1, &rect);
    cmd->IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
    cmd->IASetVertexBuffers(0, 1, &bp->vbView);
    cmd->IASetIndexBuffer(&bp->ibView);
    cmd->DrawIndexedInstanced(6, 1, 0, 0, 0);

    transitionTo(ctx, dst, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COMMON);

    if (submitCommandList(ctx, err) == 0) return false;
    presentedIdx = idx;
    return true;
}

}  // namespace

void setFrameGenParams(int mode, float weight) {
    gFrameGenMode = mode == 1 ? 1 : 0;
    gFrameGenWeight = weight < 0.0f ? 0.0f : (weight > 1.0f ? 1.0f : weight);
}

void getFrameGenParams(int& mode, float& weight) {
    mode = gFrameGenMode;
    weight = gFrameGenWeight;
}

void destroyFrameGenResources() {
    fgReleaseHistory();
    if (gFrameGen.ctx) {
        destroyCommandEncoder(gFrameGen.ctx);
        gFrameGen.ctx = nullptr;
    }
    gFrameGen.rootSig.Reset();
    gFrameGen.pso.Reset();
    gFrameGen.realFrameCounter = 0;
    gFrameGen.histFrameCounter = 0;
    gFrameGenMode = 0;
}

// ---------------------------------------------------------------------------
// P33 async：独立的 C++ 渲染线程
// ---------------------------------------------------------------------------
namespace {

// 四阶段 Windows events（manual-reset，多线程安全）
HANDLE gEvtBeginFrame     = nullptr;  // 主线程→渲染线程：开始新帧
HANDLE gEvtRecordingReady = nullptr;  // 渲染线程→主线程：可以 push 命令了
HANDLE gEvtCommandsReady  = nullptr;  // 主线程→渲染线程：所有命令已入队
HANDLE gEvtSubmitDone     = nullptr;  // 渲染线程→主线程：命令已提交（不再等 Present）

// P48（多帧飞行）：Present 完成护栏。
// 主线程不再每帧等 Present 返回，因此它可能在上一帧 Present 尚未完成时就去
// acquire 下一个 back buffer。GetCurrentBackBufferIndex 只在 Present 之后轮转，
// 提前 acquire 会拿到同一个 buffer（两帧写同一处 → 闪帧/撕裂）。
// acquireSurface 在真正 acquire 前等待「已提交帧数 == 已完成 Present 帧数」，
// 通常为 0ms（主线程录制耗时 ≫ 渲染线程 Present 耗时）。
std::mutex gPresentMtx;
std::condition_variable gPresentCv;
UINT64 gSubmittedFrames = 0;   // 已完成 ExecuteCommandLists 的帧数
UINT64 gPresentedFrames = 0;   // 已完成 Present 的帧数

// 渲染线程函数
static DWORD WINAPI renderThreadFunc(LPVOID /*param*/) {
    // 主线程每帧都会阻塞等待本线程完成提交，因此本线程处于帧关键路径上。
    // 原为 THREAD_PRIORITY_LOWEST，会被 MC 的区块构建 worker 抢占，拉长主线程
    // 的等待时间；提升到 NORMAL 以减少每帧固定同步开销。工作内容仍是
    // Close + Execute + Present，不会与主线程长时间竞争 CPU。
    SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_NORMAL);
    // P33 诊断：记录渲染线程 OS 线程 id，便于与崩溃报告里的 tid 对照，
    // 判断异常发生在渲染线程还是主线程。
    dbgLogInfo("renderThread: started tid=%lu", (unsigned long)GetCurrentThreadId());

    while (true) {
        // 步骤 1：等待主线程请求开始新帧（500ms 超时 + 每轮检查 gRenderRunning 退出）
        for (;;) {
            if (!gRenderRunning) return 0;
            DWORD r = WaitForSingleObject(gEvtBeginFrame, 500);
            if (r == WAIT_OBJECT_0) break;
            if (r == WAIT_TIMEOUT && !gRenderRunning) return 0;
        }
        if (!gRenderRunning) return 0;
        if (!gAsyncRenderCtx) continue;

        CommandContext* ctx = gAsyncRenderCtx;
        std::string err;

        // P33 fix（帧序倒置修复）：命令录制发生在主线程调用 submit() **之前**，
        // 因此渲染线程绝不能再 Reset allocator / command list —— 那会把主线程刚录制
        // 的全部命令（render pass / clear / blit / draw）丢掉，back buffer 永远不被
        // 写入，Present 只能显示未初始化内容（窗口闪烁各种颜色的根因）。
        //
        // 现在本线程只负责：Close + ExecuteCommandLists + Present。
        // allocator 的 Reset 与列表 begin 由主线程在帧开始时调用 beginCommandList
        // 完成（内部按 fenceValue-2 等待 allocator 不再被 GPU 占用）。
        // P30/P45：以下握手日志处于**每帧关键路径**（主线程阻塞等待本线程），
        // 且发生在 SetEvent(RecordingReady) 之前——stderr/文件写会直接拉长主线程
        // 的等待时间。默认日志级别（WARN=1）下必须静默，故降为 DEBUG（级别 3）。
        dbgLogDebug("renderThread: wake ctx=%p listOpen=%d", (void*)ctx, ctx->listOpen);

        // 步骤 2/3：acquireSurface 与 GPU fence 等待均已移交主线程
        // （dx12AcquireSurface + beginCommandList），本线程不再触碰 allocator/list。

        // 步骤 5：通知主线程命令已可提交
        dbgLogDebug("renderThread: signaling recordingReady ctx=%p", (void*)ctx);
        SetEvent(gEvtRecordingReady);

        // 步骤 6：等待主线程完成命令录制（超时保护：5s 后放弃当前帧）
        dbgLogDebug("renderThread: waiting for gEvtCommandsReady ctx=%p", (void*)ctx);
        // P3-native 插桩（DX12_PROF=1）：把主线程观测到的 waitSubmit 拆成
        // 「等主线程命令就绪 / Close+Execute+Signal / Present」三段，定位耗时归属。
        static const bool sProf = (getenv("DX12_PROF") != nullptr);
        static UINT64 sProfFrames = 0;
        static double sProfWaitCmdMs = 0.0, sProfSubmitMs = 0.0, sProfPresentMs = 0.0;
        const double tProfWait0 = sProf ? nowMs() : 0.0;
        int commandsWaitLoops = 0;
        for (;;) {
            if (!gRenderRunning) { destroySurfaceNoWaitIdle(getActiveSurface()); return 0; }
            DWORD r = WaitForSingleObject(gEvtCommandsReady, 500);
            if (r == WAIT_OBJECT_0) { dbgLogDebug("renderThread: commandsReady ctx=%p", (void*)ctx); break; }
            if (r == WAIT_TIMEOUT && !gRenderRunning) { destroySurfaceNoWaitIdle(getActiveSurface()); return 0; }
            // P41：超时保护——5s 内未收到 CommandsReady，说明主线程卡死，放弃本帧
            if (++commandsWaitLoops >= 10) {
                dbgLog("renderThread: commandsReady timeout after %ds, aborting frame ctx=%p",
                    commandsWaitLoops * 500 / 1000, (void*)ctx);
                if (ctx->listOpen) {
                    // P44 fix：endCommandList 内部已统一递减 gOpenListCount，
                    // 此处不再重复递减。
                    endCommandList(ctx, err);
                }
                gAsyncRenderCtx = nullptr;
                SetEvent(gEvtSubmitDone);
                break;
            }
        }

        // 步骤 7：end + submit + present
        const double tProfWait1 = sProf ? nowMs() : 0.0;
        std::string submitErr;
        UINT64 value = submitCommandList(ctx, submitErr);
        const double tProfSubmit1 = sProf ? nowMs() : 0.0;
        if (value == 0) {
            dbgLog("renderThread: submitCommandList FAILED: %s", submitErr.c_str());
            // P41 fix：不清除 surface（submit 失败不代表 surface 无效）
            if (gAsyncRenderCtx == ctx) gAsyncRenderCtx = nullptr;
            SetEvent(gEvtSubmitDone);
            continue;
        }

        // 全局 queue fence（submitCommandList 已推进 gCtx.queueFenceValue）
        ctx->lastSubmitQueueFence = gCtx.queueFenceValue;

        // per-backbuffer fence
        Dx12Surface* s = getActiveSurface();
        // P33 fix：back buffer index 必须在 presentSurface 之前捕获——presentSurface
        // 结尾会把 currentImageIndex 重置为 -1（释放 backbuffer 所有权），之后再读
        // 就只能拿到 -1，导致 surfaceFences / surfacePresentFences 永远写不进去。
        const int bbIdx = (s && s->currentImageIndex >= 0) ? s->currentImageIndex : -1;
        if (s && bbIdx >= 0) {
            if (s->surfaceFences.size() < (size_t)kSurfaceBufferCount)
                s->surfaceFences.resize(kSurfaceBufferCount, 0);
            s->surfaceFences[(size_t)bbIdx] = gCtx.queueFenceValue;
        }

        DBG_LOG_DEBUG("renderThread: submit done v=%llu qf=%llu",
            (unsigned long long)value, (unsigned long long)gCtx.queueFenceValue);

        // P48（多帧飞行）：命令已入队（ExecuteCommandLists + Signal 完成）。
        // 主线程只需知道「命令已提交」即可继续录制下一帧，**不必**再等 Present
        // 返回——把 submitDone 提前到 present 之前置位，让主线程的下一帧录制与
        // 本帧 Present 重叠执行（Present 实测 0.13-1.7ms，原为主线程每帧死等）。
        // 正确性由两点保证：
        //  1) back buffer 的 acquire 已推迟到 blit 之前，且 acquireSurface 会等待
        //     上一帧 Present 完成（gPresentCv），不会两帧写同一 back buffer；
        //  2) beginCommandList 等待本帧的 per-list fence 完成，命令列表不会被
        //     主线程在 GPU 执行期间 Reset。
        // P33 fix：标记本帧 Present 由本线程完成，让 Java 侧 present() 跳过重复
        // Present（重复 Present 会让 swapchain 连续 flip 两次 → 窗口闪烁各种颜色）。
        gAsyncOwnsPresent = true;
        {
            std::lock_guard<std::mutex> lk(gPresentMtx);
            ++gSubmittedFrames;
        }
        SetEvent(gEvtSubmitDone);

        // ---- DLSS-G：依次 Present 生成帧 + 保留的真实帧 ----
        // 必须在自定义帧生成的捕获/绘制之前执行：DLSS-G 会自己完成 Present，
        // 此时 backbuffer 已交给 DXGI，不能再被自研插值路径读取或覆盖。
        std::vector<int> dlssPresented;
        bool dlssHandledPresent = false;
        // HDR10：DLSS-G 的保留/生成纹理固定为 R8G8B8A8_UNORM（NativeBackbufferFormat
        // 也是 8-bit），无法与 R10G10B10A2 的 PQ 背缓冲对接 → HDR 下跳过。
        // 原生侧在 surface 配置阶段也会关闭 DLSS-G；这里再挡一次，防止游戏中途
        // 切换 HDR 后旧的 pending 帧仍走 8-bit 拷贝。
        if (s && !s->hdr) {
            std::string dlssErr;
            if (ngxDlssPresentGeneratedFrames(s, ctx, dlssPresented, dlssErr)) {
                dlssHandledPresent = true;
            } else if (!dlssErr.empty()) {
                static std::string lastDlssPresentErr;
                if (dlssErr != lastDlssPresentErr) {
                    lastDlssPresentErr = dlssErr;
                    dbgLog("renderThread: DLSS-G present: %s", dlssErr.c_str());
                }
            }
        }

        // ---- 图形增强：帧生成（自研帧间线性插值，非 NVIDIA DLSS-G）----
        // 捕获必须在本帧 present **之前**：Present 之后 backbuffer 归 DXGI 所有，
        // 再 CopyResource 读取属于未定义行为。
        bool fgWillDraw = false;
        {
            int fgMode = 0;
            float fgWeight = 0.5f;
            getFrameGenParams(fgMode, fgWeight);
            ++gFrameGen.realFrameCounter;
            if (fgMode == 1 && s && !dlssHandledPresent && !ngxDlssIsFgActive()) {
                std::string fgErr;
                if (!fgEnsure(s, fgErr)) {
                    static bool fgLogged = false;
                    if (!fgLogged) { fgLogged = true; dbgLog("frameGen: ensure FAILED: %s", fgErr.c_str()); }
                } else {
                    bool canInterp = false;
                    if (fgCapture(s, canInterp, fgErr)) fgWillDraw = canInterp;
                    else {
                        static bool fgLoggedCap = false;
                        if (!fgLoggedCap) { fgLoggedCap = true; dbgLog("frameGen: capture FAILED: %s", fgErr.c_str()); }
                    }
                }
            }
        }

        // present（presentSurface 返回 void）
        // DLSS-G 已经完成生成帧 + 真实帧的 Present 时跳过普通 present。
        dbgLogDebug("renderThread: about to presentSurface qf=%llu bbIdx=%d dlss=%d",
            (unsigned long long)gCtx.queueFenceValue, bbIdx, (int)dlssHandledPresent);
        if (!dlssHandledPresent) {
            presentSurface(getActiveSurface());
        }
        // P3-native 插桩：累加三段耗时，每 300 帧打印一次均值。
        if (sProf) {
            const double tProfPresent1 = nowMs();
            sProfWaitCmdMs += tProfWait1 - tProfWait0;
            sProfSubmitMs += tProfSubmit1 - tProfWait1;
            sProfPresentMs += tProfPresent1 - tProfSubmit1;
            if (++sProfFrames % 300 == 0) {
                const double inv = 1.0 / 300.0;
                dbgLog("P3-native prof n=300: waitCommands=%.2fms close+exec+signal=%.2fms present=%.2fms",
                    sProfWaitCmdMs * inv, sProfSubmitMs * inv, sProfPresentMs * inv);
                sProfWaitCmdMs = sProfSubmitMs = sProfPresentMs = 0.0;
            }
        }
        // ---- 图形增强：帧生成（绘制并 present 插值帧）----
        // 必须在 ++gPresentedFrames 之前完成：该计数器一旦递增就会放行主线程的
        // acquireSurface，与本处并发的 acquireSurfaceForFrameGen 抢同一个 back buffer。
        if (fgWillDraw && !dlssHandledPresent) {
            int fgIdx = -1;
            std::string fgErr;
            if (fgDraw(getActiveSurface(), fgIdx, fgErr)) {
                presentSurfaceInterpolated(getActiveSurface());
                if (s && fgIdx >= 0) {
                    UINT64 pv2 = ++gCtx.queueFenceValue;
                    gCtx.queue->Signal(gCtx.queueFence.Get(), pv2);
                    if (s->surfacePresentFences.size() < (size_t)kSurfaceBufferCount)
                        s->surfacePresentFences.resize(kSurfaceBufferCount, 0);
                    s->surfacePresentFences[(size_t)fgIdx] = pv2;
                }
            } else {
                static bool fgLoggedDraw = false;
                if (!fgLoggedDraw) { fgLoggedDraw = true; dbgLog("frameGen: draw FAILED: %s", fgErr.c_str()); }
            }
        }

        // P48：Present 完成，放行主线程的 back buffer acquire。
        {
            std::lock_guard<std::mutex> lk(gPresentMtx);
            ++gPresentedFrames;
        }
        gPresentCv.notify_all();

        // P33 fix：signal per-surface present fence，确保 Display Controller 完成
        // flip 后再销毁 surface。deviceWaitIdle 仅等命令队列，不等待 display controller。
        // DLSS-G 一次 Present 多张 backbuffer：全部完成后 signal 一个 fence，
        // 并把它写到每一个实际使用过的 backbuffer 下标上。
        if (!dlssPresented.empty()) {
            UINT64 pv = signalQueueFence();
            if (s) {
                if (s->surfacePresentFences.size() < (size_t)kSurfaceBufferCount)
                    s->surfacePresentFences.resize(kSurfaceBufferCount, 0);
                for (int idx : dlssPresented) {
                    if (idx >= 0 && idx < (int)kSurfaceBufferCount) {
                        s->surfacePresentFences[(size_t)idx] = pv;
                    }
                }
            }
        } else if (s && bbIdx >= 0) {
            UINT64 pv = signalQueueFence();
            if (s->surfacePresentFences.size() < (size_t)kSurfaceBufferCount)
                s->surfacePresentFences.resize(kSurfaceBufferCount, 0);
            s->surfacePresentFences[(size_t)bbIdx] = pv;
        }

        // P33 fix：在 present fence signal 之后才 flush 延迟删除对象，确保所有
        // GPU 工作（含 display controller flip）完成后才释放资源，避免 CORRUPTION。
        dbgLogDebug("renderThread: post-present qf=%llu openList=%d",
            (unsigned long long)gCtx.queueFenceValue, gOpenListCount);
        if (gOpenListCount == 0) flushPendingDeletes();

        // 步骤 8：本帧结束。submitDone 已在本帧 present **之前**置位（P48 多帧飞行），
        // 以便主线程的下一帧录制与本帧 Present 重叠，这里不再重复置位。
        dbgLogDebug("renderThread: frame done, looping back");
    }

    return 0;
}

}  // namespace

// P33 async renderer thread（外部可访问，供 destroySurface 调用）
std::thread gRenderThread;
// P33：渲染线程运行标志（外部可访问）
bool gRenderRunning = false;
// P33：当前正在处理的 ctx（外部可访问，供诊断读回检测 ASYNC 管道活跃）
CommandContext* gAsyncRenderCtx = nullptr;
// P33：本帧 Present 已由渲染线程完成（Java 侧 present() 需跳过，避免重复 Present）
bool gAsyncOwnsPresent = false;

// P48（多帧飞行）：等待所有已提交帧完成 Present。
// 主线程的 back buffer acquire 已推迟到 blit 之前（见 Dx12GpuSurface），
// 此时上一帧 Present 通常早已完成（渲染线程耗时 ≪ 主线程录制耗时）→ 通常 0ms。
// 若渲染线程落后则在此短暂阻塞——这是必要的正确性保证：GetCurrentBackBufferIndex
// 只在 Present 之后轮转，提前 acquire 会拿到同一个 back buffer（两帧写同一处
// → 闪帧/撕裂）。超时（100ms）后放行并告警，避免渲染线程异常时主线程永久挂起。
void waitForPendingPresents() {
    if (!gRenderRunning) return;
    std::unique_lock<std::mutex> lk(gPresentMtx);
    if (gPresentedFrames >= gSubmittedFrames) return;
    if (!gPresentCv.wait_for(lk, std::chrono::milliseconds(100),
            [] { return gPresentedFrames >= gSubmittedFrames || !gRenderRunning; })) {
        dbgLog("waitForPendingPresents: TIMEOUT submitted=%llu presented=%llu (render thread stalled)",
            (unsigned long long)gSubmittedFrames, (unsigned long long)gPresentedFrames);
    }
}

// 在队列上信号一个新的全局 fence 并返回其值。
// DLSS-G 一次提交后要连续 Present 多张生成帧 + 真实帧；全部 Present 完成后
// 用同一个 fence 标记所有使用过的 back buffer，destroySurface 等待该值即可
// 确保 display controller 不再持有任何一张。
UINT64 signalQueueFence() {
    if (!gCtx.queue || !gCtx.queueFence) return gCtx.queueFenceValue;
    UINT64 value = ++gCtx.queueFenceValue;
    if (FAILED(gCtx.queue->Signal(gCtx.queueFence.Get(), value))) {
        dbgLog("signalQueueFence: Signal failed value=%llu",
            (unsigned long long)value);
    }
    return value;
}

// 等待渲染线程完成当前帧：信号 beginFrame + 等 submitDone，不销毁线程本身。
// 用于 destroySurface 场景：确保渲染线程不再并发操作 swapchain 后再调用 deviceWaitIdle。
void waitForRenderThreadSubmit() {
    if (!gRenderRunning || !gRenderThread.joinable()) return;
    // 若渲染线程正在 WaitForSingleObject(gEvtBeginFrame)，SetEvent 会唤醒它；
    // 若渲染线程已完成帧循环等待 gEvtSubmitDone，SetEvent 无效（不影响）。
    SetEvent(gEvtBeginFrame);
    // 等待本帧提交完成（10s 超时，避免永久阻塞）。
    DWORD r = WaitForSingleObject(gEvtSubmitDone, 10000);
    if (r != WAIT_OBJECT_0) {
        dbgLog("waitForRenderThreadSubmit: timeout (render thread may be stuck)");
    }
    // P48：submitDone 现在在 Present **之前**置位，这里再等 Present 真正完成，
    // 保证后续 destroySurface 的 swapchain 操作（ResizeBuffers/Release）不与
    // 并发的 Present 竞争。
    waitForPendingPresents();
}

bool initAsyncRenderer(UINT workerCount) {
    std::string initErr;
    if (!ensureDevice(initErr)) return false;
    if (gRenderRunning) return true;

    // P33 fix：gEvtBeginFrame 必须是 **auto-reset**（每帧一次的触发信号）。
    // 若用 manual-reset 且无人 Reset，渲染线程完成一帧后回到等待点会立刻再次通过
    // （信号仍有效），在主线程尚未 asyncRenderBeginFrame 的情况下自旋进入下一帧；
    // 此时 gAsyncRenderCtx 可能已被 asyncRenderWaitComplete 置空、或 ctx 已被
    // destroyCommandEncoder 释放，渲染线程随即在 waitForFenceValue 里解引用悬垂
    // 指针 → 0xC0000005（ACCESS_VIOLATION）。
    // 其余三个事件保持 manual-reset（广播语义：多个等待者需同时被唤醒）。
    gEvtBeginFrame     = CreateEventW(nullptr, FALSE, FALSE, nullptr);
    gEvtRecordingReady = CreateEventW(nullptr, TRUE,  FALSE, nullptr);
    gEvtCommandsReady  = CreateEventW(nullptr, TRUE,  FALSE, nullptr);
    gEvtSubmitDone     = CreateEventW(nullptr, TRUE,  FALSE, nullptr);
    if (!gEvtBeginFrame || !gEvtRecordingReady || !gEvtCommandsReady || !gEvtSubmitDone) {
        dbgLog("initAsyncRenderer: CreateEvent failed");
        if (gEvtBeginFrame)     CloseHandle(gEvtBeginFrame);
        if (gEvtRecordingReady) CloseHandle(gEvtRecordingReady);
        if (gEvtCommandsReady)  CloseHandle(gEvtCommandsReady);
        if (gEvtSubmitDone)     CloseHandle(gEvtSubmitDone);
        return false;
    }

    gAsyncRenderCtx = nullptr;
    // P48：重置 Present 护栏计数（submit / present 各一，保持平衡）。
    {
        std::lock_guard<std::mutex> lk(gPresentMtx);
        gSubmittedFrames = 0;
        gPresentedFrames = 0;
    }
    gRenderRunning = true;
    gRenderThread = std::thread([]() {
        DWORD ret = renderThreadFunc(nullptr);
        (void)ret;
    });

    dbgLogInfo("initAsyncRenderer: started render thread");
    return true;
}

void destroyAsyncRenderer() {
    if (!gRenderRunning) return;

    if (gRenderThread.joinable()) {
        // 先发信号让渲染线程从任何等待点苏醒（manual-reset events 持久有效）
        SetEvent(gEvtBeginFrame);
        SetEvent(gEvtRecordingReady);
        SetEvent(gEvtCommandsReady);
        SetEvent(gEvtSubmitDone);
        // 再设标志，线程在下一次循环检查时看到 false 并退出
        gRenderRunning = false;
        gRenderThread.join();
    } else {
        gRenderRunning = false;
    }

    if (gEvtBeginFrame)     { CloseHandle(gEvtBeginFrame);     gEvtBeginFrame = nullptr; }
    if (gEvtRecordingReady) { CloseHandle(gEvtRecordingReady); gEvtRecordingReady = nullptr; }
    if (gEvtCommandsReady)  { CloseHandle(gEvtCommandsReady);  gEvtCommandsReady  = nullptr; }
    if (gEvtSubmitDone)     { CloseHandle(gEvtSubmitDone);     gEvtSubmitDone     = nullptr; }
    gAsyncRenderCtx = nullptr;
    dbgLogInfo("destroyAsyncRenderer: done");
}

bool asyncRenderBeginFrame(CommandContext* ctx, std::string& err) {
    if (!gRenderRunning) {
        // 渲染线程未运行 → 本帧必然走 SYNC 路径，Java 侧 present() 必须真正
        // 执行 Present，因此清除上一帧遗留的所有权标记。
        gAsyncOwnsPresent = false;
        err = "asyncRenderBeginFrame: renderer not running";
        return false;
    }
    if (getActiveSurface() == nullptr) {
        // 初始化阶段无 surface（窗口未创建），回退到同步路径
        dbgLogInfo("asyncRenderBeginFrame: no active surface, fallback sync");
        gAsyncOwnsPresent = false;
        return false;
    }
    if (gAsyncRenderCtx != nullptr) { err = "asyncRenderBeginFrame: previous frame not complete"; return false; }
    gAsyncRenderCtx = ctx;
    // P33 fix：新一帧开始，撤销上一帧的 Present 所有权标记。本帧稍后由渲染线程
    // present 后重新置 true；若本帧走 SYNC fallback（不经过本函数），标记保持
    // false，Java 侧 present() 会正常执行真正的 Present。
    gAsyncOwnsPresent = false;
    // Reset events for this frame
    ResetEvent(gEvtRecordingReady);
    ResetEvent(gEvtCommandsReady);
    ResetEvent(gEvtSubmitDone);
    // Signal start
    SetEvent(gEvtBeginFrame);
    dbgLogDebug("asyncRenderBeginFrame: signaled beginFrame ctx=%p prevFence=%llu",
        (void*)ctx, (unsigned long long)ctx->prevFenceValue);
    return true;
}

bool asyncRenderWaitComplete(CommandContext* ctx, UINT64 timeoutMs, std::string& err) {
    (void)ctx;
    if (!gRenderRunning) return false;
    // 等待 SUBMIT_DONE
    DWORD r = WaitForSingleObject(gEvtSubmitDone, (DWORD)timeoutMs);
    if (r == WAIT_OBJECT_0) {
        gAsyncRenderCtx = nullptr;
        dbgLogInfo("asyncRenderWaitComplete: OK timeout=%llu", (unsigned long long)timeoutMs);
        return true;
    }
    err = "asyncRenderWaitComplete: timeout";
    dbgLogInfo("asyncRenderWaitComplete: TIMEOUT timeout=%llu", (unsigned long long)timeoutMs);
    return false;
}

bool asyncRenderIsRecordingReady(CommandContext* ctx) {
    (void)ctx;
    if (!gRenderRunning) return false;
    // 检查 RECORDING_READY 是否已设置
    // 用 0 timeout 查询（非阻塞）
    DWORD r = WaitForSingleObject(gEvtRecordingReady, 0);
    return r == WAIT_OBJECT_0;
}

bool asyncRenderWaitRecordingReady(CommandContext* ctx, UINT64 timeoutMs) {
    (void)ctx;
    if (!gRenderRunning) return false;
    // 阻塞等待渲染线程发出 RECORDING_READY（每帧一开始就置位，正常为微秒级）。
    // 直接用 WaitForSingleObject 取代 Java 的 sleep(1) 轮询：休眠 1ms 会带来
    // 调度器/timer 粒度级别的固定开销，而本等待在主线程的帧关键路径上。
    DWORD r = WaitForSingleObject(gEvtRecordingReady, (DWORD)timeoutMs);
    return r == WAIT_OBJECT_0;
}

bool isListOpen(CommandContext* ctx) {
    return ctx && ctx->listOpen;
}

UINT currentDrawFrameSlot(CommandContext* ctx) {
    if (!ctx) return 0;
    return (UINT)(ctx->fenceValue % kDrawHeapSections);
}

void asyncSendCommandsReady(CommandContext* ctx) {
    (void)ctx;
    if (!gRenderRunning) return;
    SetEvent(gEvtCommandsReady);
}

void clearAsyncRenderCtx() {
    gAsyncRenderCtx = nullptr;
}

// CASE-0003: public wrapper for the object naming used by DRED/debug-layer output.
// Called by RT-scene resource creation so a page-fault allocation node names the
// exact BLAS / scratch / vertex / instance buffer instead of "type=34" only.
void setObjectDebugName(ID3D12Object* obj, const char* name) {
    if (!obj || !name || !name[0] || !gDebugObjectNames) return;
    setDebugNameUtf8(obj, "%s", name);
}

}  // namespace dx12mc
