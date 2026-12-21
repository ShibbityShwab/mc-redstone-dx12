package com.xgdt.dx12.lod;

import java.util.Collections;
import java.util.LinkedHashMap;
import java.util.Map;
import java.util.Set;
import java.util.concurrent.ArrayBlockingQueue;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.ThreadPoolExecutor;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.atomic.AtomicLong;

/**
 * 3D 体素 LOD 的区块网格缓存。
 *
 * <p>读 region 文件 + 网格化一块 16×16×384 的区块要几十毫秒，绝不能放在渲染线程上。
 * 这里用三条后台线程按需建网，主线程只取已经建好的结果；没建好的先跳过，下一帧再取，
 * 于是地形从近往远逐步补齐，不会卡住一帧。
 *
 * <p>顶点坐标是「世界坐标 − 锚点」：着色器里会用 {@code CameraPos} 做相机相对变换，
 * 锚点只在玩家走远 8000 方块时才换一次，所以缓存不会因为正常移动而失效。
 */
public final class LodVoxelCache {

    /**
     * 已建好网格的区块上限。四级 LOD 铺到 720 方块约需 8281 块（近处大、远处小，
     * 平均每块几十 KB），12288 给相机移动后的旧位置留出余量；LRU 回收。
     */
    private static final int MAX_MESHES = 12288;
    /** 确认读不到数据的区块上限，避免反复重读同一个未生成的区块。 */
    private static final int MAX_MISSING = 32768;
    /**
     * 读不到数据的区块第一次重试前的等待时间；连续读不到时按 2 倍指数退避，
     * 上限 {@link #MISSING_RETRY_MAX_NS}。以前整份 missing 集合每 60 秒清空一次，
     * 会把所有未生成区块一次性重新入队，队列永远排不空、完成计数也一直涨。
     */
    private static final long MISSING_RETRY_BASE_NS = 60_000_000_000L;
    private static final long MISSING_RETRY_MAX_NS = 600_000_000_000L;
    /** 每次 retryMissing() 最多放回多少个到期 key：重试必须慢慢补，不能形成突发队列。 */
    private static final int RETRY_BATCH = 32;
    /** 后台建网线程数。 */
    private static final int WORKERS = 3;
    /** 待建队列上限。 */
    private static final int QUEUE_LIMIT = 16384;

    private record Key(int x, int z, int shift) {
    }

    private final Map<Key, LodVoxelMesher.Mesh> ready = Collections.synchronizedMap(
        new LinkedHashMap<Key, LodVoxelMesher.Mesh>(1024, 0.75f, true) {
            @Override
            protected boolean removeEldestEntry(Map.Entry<Key, LodVoxelMesher.Mesh> eldest) {
                return size() > MAX_MESHES;
            }
        });

    /**
     * 读不到数据的区块 → 带指数退避的重试计划。替代以前「整份清空」的做法：
     * 只有到期的一小批 key 会被放回请求，剩下的继续按各自退避时间等待。
     */
    private final LodRetryTracker<Key> missing =
        new LodRetryTracker<>(MAX_MISSING, MISSING_RETRY_BASE_NS, MISSING_RETRY_MAX_NS);
    /** 累计放回重试的 missing key 数；诊断日志用。 */
    private final AtomicLong retried = new AtomicLong();

    private final Set<Key> pending = ConcurrentHashMap.newKeySet();

    private final ThreadPoolExecutor pool;

    /** 已完成建网的数量，主线程据此判断要不要重拼顶点缓冲。 */
    private final AtomicInteger completed = new AtomicInteger();

    /**
     * 缓存代次：换锚点 / 换世界时递增。后台线程建完网后核对代次，避免把旧坐标
     * （旧锚点）或旧世界的网格塞进刚清空的缓存。
     */
    private final AtomicInteger generation = new AtomicInteger();

    /**
     * 顶点坐标的参考锚点（方块）。顶点写成「世界坐标 − 锚点」，这样即使世界坐标很大，
     * float32 也仍然精确到毫米级。锚点只在玩家走远时才换一次，缓存长期有效。
     */
    private volatile int anchorX = Integer.MIN_VALUE;
    private volatile int anchorZ = Integer.MIN_VALUE;

    private LodVoxelCache() {
        // 队列满时直接抛 RejectedExecutionException，由 request() 把 key 从 pending
        // 里摘掉；否则 key 会永远卡在 pending 里，那一块地形再也建不出来。
        this.pool = new ThreadPoolExecutor(WORKERS, WORKERS, 30L, TimeUnit.SECONDS,
            new ArrayBlockingQueue<>(QUEUE_LIMIT), task -> {
                Thread thread = new Thread(task, "dx12-lod-voxel");
                thread.setDaemon(true);
                thread.setPriority(Thread.MIN_PRIORITY);
                return thread;
            });
        this.pool.allowCoreThreadTimeOut(true);
    }

    private static final LodVoxelCache INSTANCE = new LodVoxelCache();

    public static LodVoxelCache getInstance() {
        return INSTANCE;
    }

    /** 已完成建网的数量；渲染端据此判断要不要重拼顶点缓冲。 */
    public int completedCount() {
        return this.completed.get();
    }

    /** 已缓存网格的区块数（含空气块）；诊断用。 */
    public int readyCount() {
        return this.ready.size();
    }

    /** 已确认读不到数据的区块数；诊断用。 */
    public int missingCount() {
        return this.missing.blockedCount();
    }

    /** 累计重新放回队列的「读不到」区块数；诊断用。 */
    public long retryCount() {
        return this.retried.get();
    }

    /** 正在排队/建网的区块数；诊断用。 */
    public int pendingCount() {
        return this.pending.size();
    }

    /** 缓存代次：换世界/维度或锚点漂移时递增，渲染端据此丢弃旧顶点。 */
    public int generation() {
        return this.generation.get();
    }

    public int anchorX() {
        return this.anchorX;
    }

    public int anchorZ() {
        return this.anchorZ;
    }

    /**
     * 保证锚点在相机附近（最近的一个 16384 方块网格线，距离不超过
     * {@link LodAnchorGrid#SLACK}）。只有真正跨过半格中点才换锚点并清空缓存，
     * 因此正常游玩时顶点缓存一直有效。
     */
    public void ensureAnchor(int cameraBlockX, int cameraBlockZ) {
        int x = this.anchorX;
        int z = this.anchorZ;
        if (LodAnchorGrid.isStable(cameraBlockX, x) && LodAnchorGrid.isStable(cameraBlockZ, z)) {
            return;
        }
        synchronized (this) {
            // Double-check inside the lock, and always move to the NEAREST grid line.
            // The old lower-line snap put every camera in the outer half of a cell more
            // than ANCHOR_SLACK from the anchor: ensureAnchor() then re-selected the same
            // anchor and cleared ready/missing every frame (forest pose z=-484 vs anchor
            // -16384 was 15900 blocks away), so ready meshes never accumulated.
            if (LodAnchorGrid.isStable(cameraBlockX, this.anchorX)
                && LodAnchorGrid.isStable(cameraBlockZ, this.anchorZ)) {
                return;
            }
            this.anchorX = LodAnchorGrid.nearest(cameraBlockX);
            this.anchorZ = LodAnchorGrid.nearest(cameraBlockZ);
            this.ready.clear();
            this.missing.clear();
            // 不 pending.clear()：队列里已有同一批 key 的任务，清掉 pending 会让
            // 下一帧把同一 key 再入队一次，旧任务和新任务都按新代次建网，纯属重复。
            // 旧任务在 build() 里读到新代次/新锚点，产出的就是新缓存需要的网格。
            this.generation.incrementAndGet();
            this.completed.incrementAndGet();
        }
    }

    /**
     * 取一块区块的网格。还没建好返回 {@code null}，并在后台排入建网任务。
     */
    public LodVoxelMesher.Mesh get(int chunkX, int chunkZ, int shift) {
        Key key = new Key(chunkX, chunkZ, shift);
        LodVoxelMesher.Mesh mesh = this.ready.get(key);
        if (mesh != null) {
            return mesh;
        }
        if (this.missing.isBlocked(key)) {
            return LodVoxelMesher.Mesh.UNAVAILABLE;
        }
        // 图集 UV 未就绪时不排队：此时建出来的网格 UV 全是回退值，会被缓存复用，
        // 映射补齐后整片外圈会先闪一下再跳变。更糟的是每个未命中区块每帧都会重新
        // 入队一次，把建网线程和 completed 计数一起刷爆。等映射就绪后自然重新请求。
        if (!LodRegionCache.getInstance().isSpriteUvReady()) {
            return null;
        }
        request(key);
        return null;
    }

    private void request(Key key) {
        if (!this.pending.add(key)) {
            return;
        }
        try {
            this.pool.execute(() -> build(key));
        } catch (Throwable t) {
            this.pending.remove(key);
        }
    }

    private void build(Key key) {
        int gen = this.generation.get();
        try {
            // 锚点/世界可能在建网期间被换掉，那样这批顶点坐标就作废了。
            // 先记下当前代次与锚点，建完再核对；不一致就丢弃，下一帧按新值重新排队。
            int ax = this.anchorX;
            int az = this.anchorZ;
            LodRegionCache regionCache = LodRegionCache.getInstance();
            // 图集 UV 映射未就绪时不建网：UV 会烘进顶点并被缓存复用，启动早期
            // spriteUvMap 还是空的，此时建网整块会落到未命中回退位置，之后映射补齐
            // 相机往里走就「外圈先闪一片再跳变」。等就绪再建一次即可。
            // 不递增 completed：否则渲染端会以为「有新网格」而反复重拼空几何。
            if (!regionCache.isSpriteUvReady()) {
                return;
            }
            LodRegionCache.VoxelChunk chunk = regionCache.readVoxel(key.x(), key.z());
            if (chunk == null) {
                // 区块不存在或读盘失败：先记成空，避免反复重读同一个未生成的区块
                if (gen == this.generation.get()) {
                    this.missing.block(key, System.nanoTime());
                }
                // 没有新网格进入缓存：不递增 completed，渲染端不必为「又多了一个
                // 读不到的区块」重拼几十 MB 顶点缓冲。
                return;
            }
            // 顶点写成「世界坐标 − 锚点」：着色器里再用 CameraPos 做相机相对变换。
            // 传入 regionCache 让 mesher 查图集 UV 矩形。
            LodVoxelMesher.Mesh mesh = LodVoxelMesher.mesh(chunk, key.x(), key.z(), ax, az,
                key.shift(), regionCache);
            if (gen == this.generation.get() && ax == this.anchorX && az == this.anchorZ) {
                LodVoxelMesher.Mesh previous = this.ready.put(key, mesh);
                this.missing.forget(key);
                // 只有真正新进缓存的网格才算「几何有变化」，渲染端据此重拼。
                if (previous == null) {
                    this.completed.incrementAndGet();
                }
            }
        } catch (Throwable ignored) {
            if (gen == this.generation.get()) {
                this.missing.block(key, System.nanoTime());
            }
        } finally {
            this.pending.remove(key);
        }
    }

    /** 世界切换时清空。 */
    public void clear() {
        synchronized (this) {
            this.ready.clear();
            this.missing.clear();
            this.generation.incrementAndGet();
            // 不要归零：渲染端拿它当「有变化」的信号，归零后可能刚好等于旧值而漏掉重建
            this.completed.incrementAndGet();
        }
    }

    /**
     * 重新尝试之前判定「读不到」的区块。玩家走动时新生成的区块会陆续写进 region
     * 文件，不清掉 missing 的话体素边界永远停在第一次读取时的位置。
     */
    public int retryMissing() {
        return retryMissing(RETRY_BATCH);
    }

    /**
     * 放回至多 {@code limit} 个已到退避期限的 missing key。返回放回数量。
     * 不再清空整份 missing，也不再递增 completed（没有新几何）。
     */
    public int retryMissing(int limit) {
        int released = this.missing.releaseDue(System.nanoTime(), limit);
        if (released > 0) {
            this.retried.addAndGet(released);
        }
        return released;
    }
}
