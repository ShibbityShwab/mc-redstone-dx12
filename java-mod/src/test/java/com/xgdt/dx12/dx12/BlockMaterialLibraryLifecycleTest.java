package com.xgdt.dx12.dx12;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNotEquals;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.lang.reflect.Field;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.Future;
import java.util.concurrent.TimeUnit;
import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.BeforeEach;
import org.junit.jupiter.api.Test;

/**
 * CPU contracts for the block-average material table upload lifecycle: one-shot success,
 * single-flight worker, bounded retry after failure, and generation-guarded invalidation.
 * No client, ResourceManager, native library, or GPU is needed.
 */
final class BlockMaterialLibraryLifecycleTest {
    private static final long NOW = 1_000_000_000L;

    @BeforeEach
    @AfterEach
    void resetProductionState() {
        BlockMaterialLibrary.invalidate();
    }

    @Test
    void invalidateResetsProductionPushStateAndCachesAtomically() throws Exception {
        BlockMaterialLibrary.PushLifecycle upload = productionUploadState();
        @SuppressWarnings("unchecked")
        Map<String, Object> textures = (Map<String, Object>) staticField("TEXTURES").get(null);
        @SuppressWarnings("unchecked")
        Map<Object, Object> cache = (Map<Object, Object>) staticField("CACHE").get(null);
        textures.put("stone", null);
        cache.put(null, null);
        staticField("scannedWith").set(null, null);
        staticField("textureCount").setInt(null, 9);
        staticField("baseTextureCount").setInt(null, 3);
        staticField("normalCount").setInt(null, 3);
        staticField("specularCount").setInt(null, 3);
        assertEquals("textures=9 labpbr_n=3 labpbr_s=3 decoded_fail=0 base_blocks=3",
            BlockMaterialLibrary.summary(),
            "existing summary fields stay stable; base_blocks reports base PNGs separately");

        long worker = upload.requestWorker(NOW);
        assertNotEquals(BlockMaterialLibrary.PushLifecycle.NO_WORKER, worker);
        long token = upload.beginAttempt(worker, NOW);
        assertNotEquals(BlockMaterialLibrary.PushLifecycle.NO_GENERATION, token);
        assertEquals(BlockMaterialLibrary.PushLifecycle.AttemptResult.SUCCESS,
            upload.completeAttempt(worker, token, true, NOW));
        assertTrue(BlockMaterialLibrary.isPushed());
        assertEquals(BlockMaterialLibrary.PushLifecycle.NO_GENERATION,
            upload.beginAttempt(worker, NOW), "successful push must remain one-shot");
        long generationBefore = upload.generation();

        BlockMaterialLibrary.invalidate();

        assertFalse(BlockMaterialLibrary.isPushed(), "invalidate clears the success latch");
        assertTrue(textures.isEmpty(), "invalidate clears the texture map");
        assertTrue(cache.isEmpty(), "invalidate clears the resolved-material cache");
        assertEquals(generationBefore + 1L, upload.generation(),
            "invalidate advances the generation");
        assertEquals("textures=0 labpbr_n=0 labpbr_s=0 decoded_fail=0 base_blocks=0",
            BlockMaterialLibrary.summary());
    }

    @Test
    void onlyOneCallerCanStartThePushWorkerWhileInFlight() throws Exception {
        BlockMaterialLibrary.PushLifecycle state = new BlockMaterialLibrary.PushLifecycle();
        final int callers = 24;
        ExecutorService pool = Executors.newFixedThreadPool(callers);
        try {
            CountDownLatch ready = new CountDownLatch(callers);
            CountDownLatch go = new CountDownLatch(1);
            List<Future<Long>> results = new ArrayList<>();
            for (int i = 0; i < callers; ++i) {
                results.add(pool.submit(() -> {
                    ready.countDown();
                    go.await();
                    return state.requestWorker(NOW);
                }));
            }
            assertTrue(ready.await(5, TimeUnit.SECONDS), "all callers must reach the gate");
            go.countDown();
            int started = 0;
            long worker = BlockMaterialLibrary.PushLifecycle.NO_WORKER;
            for (Future<Long> result : results) {
                long id = result.get(5, TimeUnit.SECONDS);
                if (id != BlockMaterialLibrary.PushLifecycle.NO_WORKER) {
                    ++started;
                    worker = id;
                }
            }
            assertEquals(1, started, "exactly one concurrent caller may start the worker");
            assertNotEquals(BlockMaterialLibrary.PushLifecycle.NO_WORKER, worker);
            assertTrue(state.workerActive());

            long token = state.beginAttempt(worker, NOW);
            assertNotEquals(BlockMaterialLibrary.PushLifecycle.NO_GENERATION, token);
            assertEquals(BlockMaterialLibrary.PushLifecycle.NO_WORKER, state.requestWorker(NOW),
                "a request during the in-flight attempt must not start a second worker");
            assertEquals(BlockMaterialLibrary.PushLifecycle.NO_WORKER, state.requestWorker(NOW));
            assertEquals(token, state.attemptGeneration());
        } finally {
            pool.shutdownNow();
        }
    }

    @Test
    void failedUploadLeavesPushedFalseAndEnforcesBoundedCooldown() {
        BlockMaterialLibrary.PushLifecycle state = new BlockMaterialLibrary.PushLifecycle();
        long cooldown = BlockMaterialLibrary.PUSH_RETRY_COOLDOWN_NANOS;
        assertTrue(cooldown > 0);

        long firstWorker = state.requestWorker(NOW);
        assertNotEquals(BlockMaterialLibrary.PushLifecycle.NO_WORKER, firstWorker);
        long firstToken = state.beginAttempt(firstWorker, NOW);
        assertNotEquals(BlockMaterialLibrary.PushLifecycle.NO_GENERATION, firstToken);
        assertEquals(BlockMaterialLibrary.PushLifecycle.AttemptResult.FAILED,
            state.completeAttempt(firstWorker, firstToken, false, NOW));
        assertFalse(state.isPushed());
        assertEquals(NOW + cooldown, state.retryNotBeforeNanos());
        assertEquals(BlockMaterialLibrary.PushLifecycle.NO_GENERATION,
            state.beginAttempt(firstWorker, NOW), "failed worker retires for the cooldown");
        assertFalse(state.workerActive());

        assertEquals(BlockMaterialLibrary.PushLifecycle.NO_WORKER,
            state.requestWorker(NOW + cooldown - 1L),
            "requests inside the cooldown must not start a scan");
        assertFalse(state.workerActive());
        long secondWorker = state.requestWorker(NOW + cooldown);
        assertNotEquals(BlockMaterialLibrary.PushLifecycle.NO_WORKER, secondWorker,
            "the first request at the cooldown deadline retries");
        long secondToken = state.beginAttempt(secondWorker, NOW + cooldown);
        assertNotEquals(BlockMaterialLibrary.PushLifecycle.NO_GENERATION, secondToken);
        assertEquals(BlockMaterialLibrary.PushLifecycle.AttemptResult.SUCCESS,
            state.completeAttempt(secondWorker, secondToken, true, NOW + cooldown));
        assertTrue(state.isPushed());
        assertEquals(BlockMaterialLibrary.PushLifecycle.NO_GENERATION,
            state.beginAttempt(secondWorker, NOW + cooldown));
        assertEquals(BlockMaterialLibrary.PushLifecycle.NO_WORKER,
            state.requestWorker(NOW + cooldown * 3L),
            "success remains one-shot until invalidation");
    }

    @Test
    void generationInvalidationRejectsStaleSuccessAndRequeuesFreshAttempt() {
        BlockMaterialLibrary.PushLifecycle state = new BlockMaterialLibrary.PushLifecycle();
        long worker = state.requestWorker(NOW);
        long staleToken = state.beginAttempt(worker, NOW);
        assertNotEquals(BlockMaterialLibrary.PushLifecycle.NO_GENERATION, staleToken);

        state.invalidate();
        assertFalse(state.isPushed());
        assertTrue(state.pending(), "invalidate requeues while a worker is active");
        assertEquals(BlockMaterialLibrary.PushLifecycle.AttemptResult.STALE,
            state.completeAttempt(worker, staleToken, true, NOW));
        assertFalse(state.isPushed(), "a stale completion must never set pushed");

        long freshToken = state.beginAttempt(worker, NOW);
        assertNotEquals(BlockMaterialLibrary.PushLifecycle.NO_GENERATION, freshToken);
        assertNotEquals(staleToken, freshToken);
        assertEquals(BlockMaterialLibrary.PushLifecycle.AttemptResult.SUCCESS,
            state.completeAttempt(worker, freshToken, true, NOW));
        assertTrue(state.isPushed());
    }

    @Test
    void staleFailureDoesNotPutFreshGenerationIntoCooldown() {
        BlockMaterialLibrary.PushLifecycle state = new BlockMaterialLibrary.PushLifecycle();
        long worker = state.requestWorker(NOW);
        long staleToken = state.beginAttempt(worker, NOW);
        state.invalidate();

        assertEquals(BlockMaterialLibrary.PushLifecycle.AttemptResult.STALE,
            state.completeAttempt(worker, staleToken, false, NOW));
        assertFalse(state.isPushed());
        assertEquals(Long.MIN_VALUE, state.retryNotBeforeNanos());
        long freshToken = state.beginAttempt(worker, NOW);
        assertNotEquals(BlockMaterialLibrary.PushLifecycle.NO_GENERATION, freshToken);
        assertEquals(BlockMaterialLibrary.PushLifecycle.AttemptResult.SUCCESS,
            state.completeAttempt(worker, freshToken, true, NOW));
        assertTrue(state.isPushed());
    }

    @Test
    void oldWorkerExitCannotClobberANewlyStartedWorker() {
        BlockMaterialLibrary.PushLifecycle state = new BlockMaterialLibrary.PushLifecycle();
        long oldWorker = state.requestWorker(NOW);
        long token = state.beginAttempt(oldWorker, NOW);
        assertEquals(BlockMaterialLibrary.PushLifecycle.AttemptResult.SUCCESS,
            state.completeAttempt(oldWorker, token, true, NOW));
        assertEquals(BlockMaterialLibrary.PushLifecycle.NO_GENERATION,
            state.beginAttempt(oldWorker, NOW), "old worker retires");

        state.invalidate();
        long newWorker = state.requestWorker(NOW);
        assertNotEquals(BlockMaterialLibrary.PushLifecycle.NO_WORKER, newWorker);
        assertNotEquals(oldWorker, newWorker);
        state.workerExited(oldWorker);
        assertTrue(state.workerActive(), "old finally block must not retire the new worker");
        assertTrue(state.pending());
        long newToken = state.beginAttempt(newWorker, NOW);
        assertNotEquals(BlockMaterialLibrary.PushLifecycle.NO_GENERATION, newToken);
        assertEquals(BlockMaterialLibrary.PushLifecycle.AttemptResult.SUCCESS,
            state.completeAttempt(newWorker, newToken, true, NOW));
        assertTrue(state.isPushed());
    }

    @Test
    void resourceManagerIdentityPredicateOnlyInvalidatesOnANewNonNullManager() {
        Object first = new Object();
        Object second = new Object();
        assertFalse(BlockMaterialLibrary.resourceManagerChanged(null, null));
        assertTrue(BlockMaterialLibrary.resourceManagerChanged(null, first));
        assertFalse(BlockMaterialLibrary.resourceManagerChanged(first, first));
        assertTrue(BlockMaterialLibrary.resourceManagerChanged(first, second));
        assertFalse(BlockMaterialLibrary.resourceManagerChanged(first, null),
            "a not-ready null manager must not erase the last observed identity");
    }

    @Test
    void driverUsesLibraryLifecycleAndKeepsSingleDaemonWorkerName() throws Exception {
        String driver = Files.readString(locate(
            "src/main/java/com/xgdt/dx12/dx12/Dx12RtShadowDriver.java"));
        String library = Files.readString(locate(
            "src/main/java/com/xgdt/dx12/dx12/BlockMaterialLibrary.java"));
        assertFalse(driver.contains("materialsPushed"),
            "driver must not keep a session latch that blocks retry/reload");
        assertTrue(driver.contains("BlockMaterialLibrary.resourceManagerChanged(this.materialsResourceManager,"));
        assertTrue(driver.contains("BlockMaterialLibrary.invalidate();"));
        assertTrue(driver.contains("BlockMaterialLibrary.requestPush();"));
        assertTrue(driver.contains("BlockMaterialLibrary.materialsWanted("));
        assertFalse(driver.contains("\"dx12-block-materials\""),
            "the library owns the worker thread");
        assertTrue(library.contains(
            "new Thread(() -> runPushWorker(workerId), \"dx12-block-materials\")"));
        assertTrue(library.contains("t.setDaemon(true);"));
        assertTrue(library.contains("public static boolean requestPush()"));
    }

    private static Field staticField(String name) throws NoSuchFieldException {
        Field field = BlockMaterialLibrary.class.getDeclaredField(name);
        field.setAccessible(true);
        return field;
    }

    private static BlockMaterialLibrary.PushLifecycle productionUploadState() throws Exception {
        Field field = staticField("UPLOAD");
        return (BlockMaterialLibrary.PushLifecycle) field.get(null);
    }

    private static Path locate(String relative) {
        try {
            Path location = Path.of(BlockMaterialLibraryLifecycleTest.class.getProtectionDomain()
                .getCodeSource().getLocation().toURI());
            for (Path directory = location; directory != null; directory = directory.getParent()) {
                Path direct = directory.resolve(relative);
                if (Files.isRegularFile(direct)) {
                    return direct;
                }
                Path nested = directory.resolve("java-mod").resolve(relative);
                if (Files.isRegularFile(nested)) {
                    return nested;
                }
            }
        } catch (Exception ignored) {
            // Fall through to the working-directory candidates.
        }
        for (Path candidate : List.of(Path.of(relative), Path.of("java-mod", relative))) {
            if (Files.isRegularFile(candidate)) {
                return candidate;
            }
        }
        throw new IllegalStateException("cannot locate " + relative);
    }
}
