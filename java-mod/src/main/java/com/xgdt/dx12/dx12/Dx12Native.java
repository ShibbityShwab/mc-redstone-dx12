package com.xgdt.dx12.dx12;

import java.io.InputStream;
import java.nio.ByteBuffer;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.StandardCopyOption;

/**
 * JNI bridge for the dx12-mc C++ native library.
 *
 * The native symbols exported by dx12_mc.dll are named
 * {@code Java_com_dx12_dx12_Dx12Native_<method>}, so this class MUST be
 * {@code com.xgdt.dx12.dx12.Dx12Native} and method names MUST match exactly.
 *
 * The DLL is extracted from the mod JAR into {@code <user.dir>/dx12mod/}
 * so the launcher's working directory always holds a copy that matches the JAR.
 *
 * <p>2026-12-14: the idle P33 parallel-bundle / descriptor / fence / executor product path was
 * deleted. The {@code dx12AsyncBundle*}, {@code dx12AsyncDescriptor*}, {@code dx12AsyncFence*},
 * {@code dx12AsyncExecutor*}, {@code dx12AsyncPrepare*}, {@code dx12AsyncCurrentFrame*} and
 * {@code dx12ExecuteBundle} declarations remain only for ABI v1 symbol parity (199 exports); their
 * native bodies are typed-failure stubs ({@code false}, {@code 0}, or {@code -1}). The live async
 * submit/present worker ({@code dx12InitAsyncRenderer}, {@code dx12AsyncRender*},
 * {@code dx12AsyncSendCommandsReady}) is a different family and is unchanged.
 */
public final class Dx12Native {
    private static boolean loaded = false;

    /**
     * é«˜é¢‘è¯Šæ–­æ—¥å¿—å¼€å…³ï¼šè®¾ç½®çŽ¯å¢ƒå˜é‡ DX12_LOG_VERBOSE=1 å¼€å¯ï¼Œé»˜è®¤å…³é—­ã€‚
     * ä¸Ž native ä¾§æ—¥å¿—çº§åˆ«åŒæ¬¾çŽ¯å¢ƒå˜é‡ï¼›Java ç«¯æ¯å¸§/æ¯è°ƒç”¨çš„è¯Šæ–­æ‰“å°å‡ä»¥æ­¤é—¨æŽ§ï¼Œ
     * é¿å…æµ·é‡ System.err åŒæ­¥ I/O æ‹–åž®å¸§çŽ‡ï¼ˆP29 å¸§æ•°ä¿®å¤ï¼‰ã€‚
     */
    public static final boolean LOG_VERBOSE = "1".equals(System.getenv("DX12_LOG_VERBOSE"));

    /**
     * å¸§æ—¶é—´æ’æ¡©å¼€å…³ï¼ˆP3ï¼‰ï¼šè®¾ç½®çŽ¯å¢ƒå˜é‡ DX12_PROF=1 å¼€å¯ï¼Œé»˜è®¤å…³é—­ã€‚
     * ä¸Ž LOG_VERBOSE åˆ†ç¦»â€”â€”åŽè€…ä¼šé™„å¸¦å¤§é‡è¯Šæ–­æ—¥å¿—ï¼Œä¼šå¹²æ‰°è®¡æ—¶ã€‚
     */
    public static final boolean PROF = LOG_VERBOSE || "1".equals(System.getenv("DX12_PROF"));

    static {
        loadNativeLibrary();
    }

    /** native åº“æ˜¯å¦åŠ è½½æˆåŠŸï¼ˆOpenGL å›žé€€æ—¶ä¸º falseï¼Œè°ƒç”¨ native æ–¹æ³•ä¼šæŠ› UnsatisfiedLinkErrorï¼‰ã€‚ */
    public static boolean isLoaded() {
        return loaded;
    }

    private static void loadNativeLibrary() {
        if (loaded) return;
        try {
            String libName = "dx12_mc.dll";
            Path dllDir = Path.of(System.getProperty("user.dir"), "dx12mod");
            Files.createDirectories(dllDir);
            Path dllPath = dllDir.resolve(libName);

            // ä¸Ž JAR å†…èµ„æºåš**å†…å®¹æ¯”å¯¹**ï¼šåªæœ‰æœ¬åœ°æ–‡ä»¶ä¸Ž JAR å†…å­—èŠ‚å®Œå…¨ç›¸åŒæ—¶æ‰
            // è·³è¿‡æå–ï¼Œå¦åˆ™ä¸€å¾‹ç”¨ JAR é‡Œçš„ DLL è¦†ç›–æœ¬åœ°ã€‚
            // æ—©æœŸç”¨ã€Œæœ¬åœ° mtime æ›´æ–° ä¸” å¤§å°ç›¸åŒã€åˆ¤å®šï¼Œä½† JAR æ¡ç›®æ—¶é—´æˆ³å›ºå®šä¸º
            // 1980 epochã€ä¸”ä¸åŒå†…å®¹çš„ DLL å¯èƒ½å¤§å°æ°å¥½ç›¸åŒ â€”â€” ä¼šå¯¼è‡´æ–° DLL è¢«æ—§
            // æœ¬åœ°æ–‡ä»¶æŒ¡ä½ï¼ˆæ›¾å¯¼è‡´ native æ”¹åŠ¨ä¸€ç›´ä¸ç”Ÿæ•ˆï¼‰ã€‚
            boolean useJarDll = true;
            if (Files.exists(dllPath)) {
                try (InputStream in = Dx12Native.class.getResourceAsStream("/" + libName)) {
                    if (in != null) {
                        byte[] jarBytes = in.readAllBytes();
                        byte[] localBytes = Files.readAllBytes(dllPath);
                        if (java.util.Arrays.equals(jarBytes, localBytes)) {
                            useJarDll = false;
                        }
                    }
                } catch (Exception ignored) {}
            }

            if (useJarDll) {
                try (InputStream in = Dx12Native.class.getResourceAsStream("/" + libName)) {
                    if (in != null) {
                        Files.copy(in, dllPath, StandardCopyOption.REPLACE_EXISTING);
                    } else {
                        System.err.println("[dx12] " + libName + " not found in JAR resources");
                        return;
                    }
                }
            }

            System.load(dllPath.toAbsolutePath().toString());
            loaded = true;
            System.out.println("[dx12] Native library loaded from: " + dllPath);
            System.out.println("[dx12] é«˜é¢‘è°ƒè¯•æ—¥å¿—"
                + (LOG_VERBOSE ? "å·²å¼€å¯ (DX12_LOG_VERBOSE=1)" : "å·²å…³é—­ï¼Œå¦‚éœ€å¼€å¯è¯·è®¾ç½®çŽ¯å¢ƒå˜é‡ DX12_LOG_VERBOSE=1"));
            System.out.println("[dx12] è¯Šæ–­ GREEN ç€è‰²å™¨æ³¨å…¥å·²å…³é—­ï¼Œå¦‚éœ€å¼€å¯è¯·è®¾ç½®çŽ¯å¢ƒå˜é‡ DX12_DIAG_GREEN=1");
            System.out.println("[dx12] è¯Šæ–­ WHITE ç€è‰²å™¨æ³¨å…¥å·²å…³é—­ï¼Œå¦‚éœ€å¼€å¯è¯·è®¾ç½®çŽ¯å¢ƒå˜é‡ DX12_DIAG_WHITE=1");
        } catch (Exception e) {
            System.err.println("[dx12] Failed to load native library: " + e.getMessage());
        }
    }

    /**
     * Probe D3D12 device creation + run the native resource self-test.
     *
     * @return adapter name + feature level + self-test result
     *         (e.g. "NVIDIA GeForce RTX 4090 (D3D_FEATURE_LEVEL 12_1); SELF-TEST OK (...)")
     */
    public static native String dx12CreateDevice();

    /**
     * Query DX12 Ultimate capabilities (feature level / DXR / mesh shader / VRS /
     * sampler feedback), e.g. "featureLevel=12_2;raytracing=1.1;device5=1;...".
     */
    public static native String dx12GetCapabilities();

    /**
     * Run the native DXR smoke test (single-triangle BLAS/TLAS, RTPSO,
     * DispatchRays 64x64, GPU readback). Returns a one-line result summary.
     */
    public static native String dx12RunDxrSmokeTest();

    // -----------------------------------------------------------------------
    // P68ï¼šä¸–ç•Œå‡ ä½•å…‰è¿½ï¼ˆåŒºå—ç½‘æ ¼ â†’ BLAS ç¼“å­˜ + TLAS é‡å»º + DispatchRaysï¼‰
    // -----------------------------------------------------------------------

    /**
     * ä¸Šä¼ /æ›´æ–°ä¸€ä¸ªåŒºå— section çš„ç½‘æ ¼å‡ ä½•åˆ°å…‰è¿½åœºæ™¯ã€‚
     *
     * @param key           section å”¯ä¸€é”®ï¼ˆSectionPos.asLong()ï¼‰
     * @param layer         ChunkSectionLayer.ordinal()ï¼ˆåŒä¸€ section å„å±‚æ˜¯ç‹¬ç«‹ç½‘æ ¼ï¼‰
     * @param cx,cy,cz      section åŽŸç‚¹ï¼ˆåŒºå—åæ ‡ï¼ŒTLAS å®žä¾‹å¹³ç§» = åæ ‡ * 16ï¼‰
     * @param vertexBuffer  CPU ä¾§ DirectByteBufferï¼ˆBLOCK é¡¶ç‚¹ï¼Œstride 40ï¼‰
     * @param vertexStride  é¡¶ç‚¹æ­¥é•¿ï¼ˆå­—èŠ‚ï¼‰
     * @param vertexCount   é¡¶ç‚¹æ•°
     * @param indexBuffer   CPU ä¾§ DirectByteBufferï¼ˆR16/R32 ç´¢å¼•ï¼‰
     * @param indexCount    ç´¢å¼•æ•°
     * @param index32       ç´¢å¼•æ˜¯å¦ä¸º 4 å­—èŠ‚
     */
    public static native boolean dx12RtUpdateSection(long key, int layer,
        int cx, int cy, int cz,
        ByteBuffer vertexBuffer, int vertexStride, int vertexCount,
        ByteBuffer indexBuffer, int indexCount, boolean index32);

    /** ç§»é™¤ä¸€ä¸ª sectionï¼ˆåŒºå—å¸è½½/é‡å»ºï¼‰ã€‚ */
    public static native boolean dx12RtRemoveSection(long key);

    /** æ¸…ç©ºæ•´ä¸ªå…‰è¿½åœºæ™¯ï¼ˆæ¢ç»´åº¦/é€€å‡ºä¸–ç•Œï¼‰ã€‚ */
    public static native void dx12RtClearScene();

    /** æäº¤å½“å‰å¸§çš„ BLAS åˆ†å¸§æž„å»º + TLAS é‡å»ºï¼ˆéœ€åœ¨å‘½ä»¤ä¸Šä¸‹æ–‡å½•åˆ¶æœŸé—´è°ƒç”¨ï¼‰ã€‚ */
    public static native boolean dx12RtBuildScene(long ctx);

    /**
     * å½•åˆ¶ä¸€æ¬¡ DispatchRaysï¼šä»¥åœºæ™¯æ·±åº¦é‡å»ºä¸–ç•Œä½ç½®ï¼Œè¾“å‡ºå¯è§æ€§çº¹ç†ã€‚
     *
     * @param ctx           å‘½ä»¤ä¸Šä¸‹æ–‡å¥æŸ„
     * @param depthView     æ·±åº¦çº¹ç†è§†å›¾å¥æŸ„ï¼ˆt0ï¼‰
     * @param outTexture    è¾“å‡ºçº¹ç†å¥æŸ„ï¼ˆu0ï¼Œéœ€å¸¦ UAV æ ‡å¿—ä½ï¼‰
     * @param uniformBuffer uniform ç¼“å†²å¥æŸ„ï¼ˆb0ï¼‰
     * @param uniformOffset æœ¬ pass çš„ uniform æ§½ä½å­—èŠ‚åç§»
     */
    public static native boolean dx12RtDispatch(long ctx, long depthView, long outTexture,
        long uniformBuffer, int uniformOffset, int width, int height);

    /** è¿”å›ž "sections=%d built=%d tris=%d tlas=%s" ç»Ÿè®¡ä¸²ã€‚ */
    public static native String dx12RtStats();

    /**
     * å†…ç½®å¤ªé˜³é˜´å½±æ¨¡å¼å¼€å…³ï¼ˆ{@code rt_shadows=1} æ—¶ç”±
     * {@link Dx12RtShadowDriver} è°ƒç”¨ï¼‰ã€‚åªå†™ dll-diag.logï¼Œä¸åˆ†é…ä»»ä½• GPU èµ„æºï¼š
     * æ——æ ‡ä¸º 0 æ—¶è¯¥æ–¹æ³•æ ¹æœ¬ä¸ä¼šè¢«è°ƒç”¨ã€‚
     */
    public static native void dx12RtSetBuiltinMode(boolean enabled);

    /**
     * åªåˆ›å»º RTPSOï¼ˆä¸å½•ä»»ä½•å‘½ä»¤ï¼‰ï¼Œç”¨äºŽåœ¨ä¸»èœå•è¯æ˜Ž DXR ç®¡çº¿å¯ç”¨ã€‚
     * æˆåŠŸæ—¶ dll-diag.log å‡ºçŽ° {@code rt-shadow RTPSO ready}ã€‚
     */
    public static native boolean dx12RtEnsurePipeline();

    /**
     * å¤ªé˜³åœ†é”¥è½¯é˜´å½±å‚æ•°ï¼ˆ{@code rt_sun_angle} / {@code rt_samples}ï¼‰ã€‚
     *
     * <p>å…‰è¿½ç€è‰²å™¨åœ¨è¿è¡Œæ—¶ç”± DXC ç¼–è¯‘ï¼Œä¸¤è€…éƒ½æ˜¯ç¼–è¯‘æœŸå®ï¼Œå› æ­¤åœ¨å»º RTPSO æ—¶
     * ç”Ÿæ•ˆï¼ˆä¹‹åŽåªå†™ä¸€æ¬¡ dll-diag.log è¯´æ˜Žæ”¹åŠ¨éœ€è¦é‡å¯ï¼‰ã€‚ä¸åˆ†é… GPU èµ„æºï¼Œ
     * {@code rt_shadows=0} æ—¶æ ¹æœ¬ä¸ä¼šè¢«è°ƒç”¨ã€‚
     *
     * @param angleDeg å¤ªé˜³è§’åŠå¾„ï¼ˆåº¦ï¼‰ï¼šåŠå½±åŠå®½ = è·ç¦» * tan(è¯¥å€¼)ï¼›0 = ç¡¬é˜´å½±
     * @param samples  æ¯åƒç´ å…‰çº¿æ•° 1..8ï¼ˆè¶Šç•Œè‡ªåŠ¨å¤¹ç´§ï¼‰
     */
    public static native void dx12RtSetSunCone(float angleDeg, int samples);

    /**
     * One-shot diagnosis of the RT sun-visibility mask.
     *
     * <p>Reads back {@code tex} (the RGBA16_FLOAT visibility texture) and logs
     * {@code rt-shadow mask stats}: min / mean / max, the fraction of fully shadowed (0),
     * fully lit (1) and penumbra (0&lt;v&lt;1) pixels, and writes the decoded mask to
     * {@code rt-shadow-mask.pgm} for an image diff. Blocking (deviceWaitIdle): call at most
     * once per session, after the dispatch, outside the render pass.
     *
     * <p>This is the evidence that the mask actually reaches the composite: a sun-lit ground
     * plane must be non-zero (near 1) and an occluder must produce exact zeros.
     *
     * @param tag    label printed in the log line (e.g. {@code "rt-mask"})
     * @param label  file label for {@code rt-shadow-mask-<label>.pgm}; pass the sample identity
     *               (e.g. {@code "resolved-f0120"}) so a sampling series or a live A/B keeps
     *               every leg instead of overwriting one file.
     * @return a one-line summary, or null when the readback failed
     */
    public static native String dx12RtMaskStats(long texHandle, String tag, String label);

    /**
     * RTGI radiance pass (rt_lighting=1, docs/RTGI-RADIANCE-SPEC.md).
     *
     * <p>Dispatches the multi-light radiance ray-generation (sun cone + sky dome +
     * Horizon-style grid block lights) into two caller-owned RGBA16F UAV textures:
     * the shadowed radiance and its unshadowed reference. Their ratio is the
     * scale-invariant light fraction the denoiser and linear composite consume.
     *
     * <p>Only called while {@code rt_lighting=1}; the legacy mask path never enters
     * this method (the native side also latches the mode and refuses otherwise).
     *
     * @param ctx            command context
     * @param depthView      depth texture view (t0)
     * @param radianceTex    RGBA16F UAV, receives shadowed radiance (u0)
     * @param referenceTex   RGBA16F UAV, receives the unshadowed reference (u1)
     * @param uniformBuffer  the same 1024-byte ShaderPackUniforms slot the mask uses
     * @param cameraX/Y/Z    camera world position; the light grid is centred here
     */
    public static native boolean dx12RtDispatchRadiance(long ctx, long depthView,
        long radianceTex, long referenceTex, long uniformBuffer, int uniformOffset,
        int width, int height, float cameraX, float cameraY, float cameraZ);

    /**
     * One-shot 5-band readback of an RGBA16F radiance target: five full rows at
     * 10/30/50/70/90% of the frame, reporting per-band mean luminance/RGB and the
     * lit fraction. Blocking (deviceWaitIdle): diagnostics cadence only.
     */
    public static native String dx12RtRadianceStats(long texHandle, String tag, String label);

    /**
     * RT water reflections ({@code rtx_reflections=1}). One reflection ray per
     * water pixel (located from the frontend water mask) against the live TLAS;
     * hits are shaded by the world-colour copy at the hit's projected screen
     * position. Writes (reflected colour, Fresnel weight) into an RGBA16F UAV.
     *
     * @param waterMaskView SRV of the frontend water mask (R32_FLOAT)
     * @param sceneColorView SRV of the world-colour copy
     */
    public static native boolean dx12RtDispatchReflections(long ctx, long depthView,
        long outTex, long sceneColorView, long uniformBuffer, int uniformOffset, int width,
        int height, float cameraX, float cameraY, float cameraZ);

    /**
     * Opt-in DXR path-tracing prototype ({@code rt_path_trace=1}, ABI v2 addition).
     *
     * <p>Traces the existing main and water TLASes with the existing block-light store and writes
     * four RGBA16F signals: direct diffuse, indirect diffuse, direct specular, indirect specular.
     * {@code uniformBuffer}/{@code uniformOffset} point at a 224-byte {@code PathTraceConstants}
     * block written by the caller. Java only calls this while {@code rt_path_trace=1}; the native
     * pipeline is created lazily on the first call, so the shipped default never creates or
     * dispatches it.
     */
    public static native boolean dx12RtDispatchPathTrace(long ctx, long directDiffuseTex,
        long indirectDiffuseTex, long directSpecularTex, long indirectSpecularTex,
        long uniformBuffer, int uniformOffset, int width, int height,
        float cameraX, float cameraY, float cameraZ);

    /**
     * Opt-in path-tracer scoped dynamic proxies (ABI v2 addition): flat float array of up to 32
     * boxes × 16 floats: (minX,minY,minZ,kind), (maxX,maxY,maxZ,0), (r,g,b,emission), reserved.
     * Uploaded by Java only while {@code rt_path_trace=1}; the next path-trace dispatch consumes
     * them as analytic AABB proxies, not as TLAS meshes.
     */
    public static native void dx12RtPathTraceSetEntityBoxes(float[] boxes, int count);

    /**
     * Opt-in path-tracer block-atlas binding (ABI v2 addition, P-020c): the native
     * {@code Dx12GpuTextureView} registry handle of the stitched Minecraft block atlas
     * ({@code Minecraft.getAtlasManager().getAtlasOrThrow(AtlasIds.BLOCKS).getTexture()
     * .textureView()} cast to {@code Dx12GpuTextureView}; its {@code handle()}, <em>not</em> a
     * raw descriptor pointer). {@code 0} means the atlas is unavailable (loading, reloaded or
     * not a Dx12 view): the next {@code dx12RtDispatchPathTrace} then binds a NULL SRV at
     * {@code t11} and keeps the block-average material fallback unchanged. The adapter calls
     * this every frame while {@code rt_path_trace=1}; the native bridge copies the view's
     * persistent SRV into the path-trace descriptor set, so the view must stay alive until the
     * following dispatch has been recorded.
     */
    public static native void dx12RtPathTraceSetAtlasSrv(long atlasViewHandle);

    /**
     * Opt-in path-tracer per-texel LabPBR sidecar atlases (ABI v2 addition, P-020c): two tightly
     * packed RGBA8 row-major atlases laid out exactly like the stitched {@code minecraft:blocks}
     * atlas ({@code width*height*4} bytes each; the standard atlas is 2048x2048). {@code specular}
     * is the LabPBR {@code _s} map (roughness/F0/metal/emissive), {@code normal} the {@code _n}
     * tangent-space normal map. An empty array marks that sidecar as absent; both empty (or
     * width/height 0) clears the binding and keeps the exact block-average fallback. The native
     * bridge uploads each atlas once per call into pipeline-owned RGBA8_UNORM textures bound at
     * {@code t12}/{@code t13}; unchanged data is never re-sent per frame. Called by the adapter
     * only when the atlas or resource manager changes while {@code rt_path_trace=1}.
     */
    public static native void dx12RtPathTraceSetLabPbrAtlases(int width, int height,
        byte[] specular, byte[] normal);

    /**
     * Opt-in path-tracer dedicated first-bounce guide copy (ABI v2 addition, R-002/F-011-A):
     * copies the native pipeline-owned RGBA8_UNORM primary-guide texture (written on every path
     * raygen dispatch, never read or modified by Ray Regeneration) into the caller's own
     * RGBA8_UNORM preview target on the same open command list. {@code guideTexHandle} is the
     * {@code Dx12GpuTexture.handle()} of that preview target (same render size as the path-trace
     * signals). Returns {@code true} only when the dedicated guide exists and the copy was
     * recorded; {@code false} means the Java preview must keep the legacy in-band alpha decoding
     * (the RR-denoised direct alphas) for that frame. Called only while {@code rt_path_trace=1}.
     */
    public static native boolean dx12RtPathTraceGuideCopy(long ctx, long guideTexHandle);

    /**
     * Opt-in path-tracer additive primary-emission copy (ABI v2 addition, PT-08/P-020d):
     * copies the native pipeline-owned RGBA16F linear-HDR primary-emission channel (u10,
     * written on every path raygen dispatch, never read or modified by Ray Regeneration) into
     * the caller's own RGBA16F preview target on the same open command list.
     * {@code emissionTexHandle} is the {@code Dx12GpuTexture.handle()} of that preview target
     * (same render size as the path-trace signals). Returns {@code true} only when the channel
     * exists and the copy was recorded; {@code false} means the Java preview must disable the
     * additive emission contribution for that frame (non-emissive pixels are unchanged). Called
     * only while {@code rt_path_trace=1}.
     */
    public static native boolean dx12RtPathTraceEmissionCopy(long ctx, long emissionTexHandle);

    /**
     * Opt-in path-tracer full-RGB specular F0 guide copy (ABI v2 addition, coloured-metal F0
     * slice): copies the native pipeline-owned RGBA16F specular-albedo guide (u9, written by the
     * path raygen as {@code rgb = sqrt(saturate(F0.rgb))}, alpha 1; Ray Regeneration only reads
     * it as its specularAlbedo guide) into the caller's own RGBA16F preview target on the same
     * open command list. {@code specularTexHandle} is the {@code Dx12GpuTexture.handle()} of
     * that same-size target. Returns {@code true} only when the guide exists and the copy was
     * recorded; {@code false} means the Java preview keeps the scalar 7-bit F0 from u6 / the
     * legacy alphas replicated across RGB for that frame. Called only while
     * {@code rt_path_trace=1}.
     */
    public static native boolean dx12RtPathTraceSpecularGuideCopy(long ctx, long specularTexHandle);

    /** One-shot 5-band reflection readback (blocking; diagnostics cadence only). */
    public static native String dx12RtReflectionStats(long texHandle, String tag,
        String label);

    /** Block lights currently stored (0 when rtx_lights is off). */
    public static native int dx12RtxLightsCount();

    /**
     * Direct-diffuse diagnostics: read back the current frame's radiance ring (the signal fed
     * to FSR Ray Regeneration and the radiance it returned) and report their means plus the
     * per-pixel transfer ratio.
     *
     * <p>Why: on the direct-diffuse path the resolved visibility is
     * {@code denoised_radiance / (albedo * N.L * sun)}. If the denoiser systematically rescales
     * its output, the visibility is wrong by exactly that factor. A converged denoiser on a
     * static pose reports {@code ratio(means) ~= 1.00}; a warm-up ramp reports a ratio well below
     * 1 that climbs across the sampling series. Blocking (deviceWaitIdle); diagnostics only.
     *
     * @return a one-line summary (also written to {@code dll-diag.log})
     */
    public static native String dx12RtDenoiseRadianceStats();

    /**
     * AMD FSR Ray Regeneration（FSR SDK 2.4 降噪器）配置。
     *
     * <p>The shared G-buffer / FFX_DENOISER_SIGNAL_DIRECT_DIFFUSE contract is
     * automatic: the driver builds rt_gbuffer's guides immediately before the
     * dispatch whenever the denoiser is active, and native selects the contract
     * from their presence. {@code signal} is the FALLBACK contract used only
     * when no guides are available.
     *
     * @param enabled        {@code rt_shadows=1 && rt_denoise=1}
     * @param signal         0 = specular-occlusion，1 = ambient-occlusion，
     *                       2 = dominant-light-visibility（带半影角半径）
     * @param penumbraTenths 二值可见性掩码的抖动圆盘半径（0.1 渲染像素；0 = 抖动关闭）
     */
    public static native void dx12RtDenoiseConfigure(boolean enabled, int signal,
        int penumbraTenths);

    // ------------------------------------------------------------------
    // Shared G-buffer: one render-resolution guide set that every consumer
    // reads (Ray Regeneration, hand denoiser). Native side:
    // dx12native/native/src/rt_gbuffer.cpp.
    //
    // NOT a user switch: the driver enables it exactly while rt_denoise=1 needs
    // it, and leaves it off for the shipped rt_denoise=0 profile (measured
    // identical to the pre-G-buffer path). Provenance of each guide is printed
    // once per session to dll-diag.log (gbufProvenanceLine) and to latest.log
    // through dx12RtGbufferStatus().
    // ------------------------------------------------------------------

    /** Enabled by the driver when the denoiser needs guides; not a user setting. */
    public static native void dx12RtGbufferConfigure(boolean enabled);

    /**
     * Records the R32_FLOAT water mask the frontend binds for
     * terrain_translucent (LevelTargetBundle.waterMask). Passed per frame (0 =
     * unavailable) because the mask belongs to the level target bundle and is
     * closed when the level unloads: the native side revalidates it every frame
     * instead of caching a handle that could dangle.
     *
     * <p>It is the one real per-pixel material signal this client has, so it is
     * what makes material class 2 / roughness 0.05 work in the G-buffer.
     */
    public static native boolean dx12RtGbufferFrame(long ctx, long colour,
        long visibility, long waterMask, float[] camera, int width, int height);

    /** "gbuffer enabled=1 frames=N ... | normal=... albedo=... roughness=..." */
    public static native String dx12RtGbufferStatus();

    /**
     * æŠŠ RT é˜´å½±å¯è§æ€§æŽ©ç é™å™ªåŽå†™å…¥ {@code outDenoised}ï¼ˆR16_FLOAT + UAVï¼‰ã€‚
     *
     * <p>{@code camera} ä¸º 86 ä¸ª floatï¼šviewProj / invViewProj / prevViewProj /
     * view / projectionï¼ˆå„ 16ï¼‰ã€cameraPosï¼ˆ3ï¼‰ã€lightDirectionï¼ˆ3ï¼‰ã€‚
     * è¿”å›ž false è¡¨ç¤ºé™å™ªä¸å¯ç”¨ï¼ˆDLL ç¼ºå¤±ã€context å¤±è´¥ã€å¼•å¯¼è¾“å…¥ç¼ºå¤±ç­‰ï¼‰â€”â€”
     * è°ƒç”¨æ–¹å¿…é¡»å›žé€€åˆ°åŽŸå§‹æŽ©ç åˆæˆï¼Œç»ä¸ä¼šæŠ›å¼‚å¸¸ã€‚
     */
    public static native boolean dx12RtDenoiseDispatch(long ctx, long visibility,
        long outDenoised, float[] camera, int width, int height);

    /**
     * Radiance-mode denoise ({@code rt_lighting=1}): same camera block and same
     * DIRECT_DIFFUSE contract as {@link #dx12RtDenoiseDispatch}, but the signal is
     * the RTGI radiance pass's shadowed radiance and its unshadowed reference
     * (both RGBA16F). The output is the resolved visibility (R16F) the linear
     * composite reads; the native resolve divides by {@code dot(albedo,
     * reference)}, so the albedo estimate cancels exactly as in the sun-mask path.
     *
     * @param radiance  RGBA16F shadowed radiance from {@code dx12RtDispatchRadiance}
     * @param reference RGBA16F unshadowed reference from the same dispatch
     */
    public static native boolean dx12RtDenoiseRadianceDispatch(long ctx, long visibility,
        long radiance, long reference, long outDenoised, float[] camera, int width,
        int height);

    /** é™å™ªå™¨çŠ¶æ€ï¼ˆDLL ç‰ˆæœ¬ã€contextã€æœ€åŽä¸€æ¬¡ dispatch æ‘˜è¦ï¼‰ã€‚ */
    public static native String dx12RtDenoiseStatus();

    /** ç‹¬ç«‹è‡ªæ£€ï¼ˆæ—  JVM ä¹Ÿèƒ½è·‘ï¼‰ï¼šè¾“å‡º raw/denoised è¯æ®å›¾å¹¶è¿”å›žæ‘˜è¦ä¸²ã€‚ */
    public static native String dx12RtDenoiseSmokeTest();

    // ------------------------------------------------------------------
    // 手写降噪器（rt_hand_denoise，先于 FSR Ray Regeneration 运行）
    // ------------------------------------------------------------------

    /**
     * 手写降噪器配置。
     *
     * @param enabled         {@code rt_shadows=1 && rt_hand_denoise=1}
     * @param strengthPercent {@code rt_hand_denoise_strength}（0..100）
     */
    public static native void dx12RtHandDenoiseConfigure(boolean enabled,
        int strengthPercent);

    /**
     * 把 RT 阴影可见性掩码做一次时空滤波后写入 {@code outHand}（R16_FLOAT + UAV）。
     *
     * <p>{@code camera} 与 {@link #dx12RtDenoiseDispatch} 是同一份 86 个 float 的
     * 相机块（这里只用 viewProj / invViewProj / cameraPos）。深度与运动矢量取自
     * FSR 4 的同一份逐帧捕获，没有第二条路径。
     *
     * <p>返回 false 表示本帧不可用（无捕获、资源创建失败、dispatch 失败等）——
     * 调用方必须回退到原始掩码，绝不抛异常。
     */
    public static native boolean dx12RtHandDenoiseDispatch(long ctx, long visibility,
        long outHand, float[] camera, int width, int height);

    /** 手写降噪器状态（是否启用、最后一次成功的尺寸 / 重置计数）。 */
    public static native String dx12RtHandDenoiseStatus();

    /** 离屏测量（真实着色器 + 真实 AMD 降噪器）：结果数字写入 dll-diag.log。 */
    public static native String dx12RtHandDenoiseMeasure();

    // ------------------------------------------------------------------
    // AMD FidelityFX Radiance Caching (NRC 0.9.0) - GI sampling loop.
    //
    // Native side: dx12native/native/src/nrc_gi.cpp (stages A-D).
    // rt_nrc=0 means none of these are called, so the stage is inert.
    // ------------------------------------------------------------------

    /**
     * Push the rt_nrc tuning knobs to native. Called once per session, and again
     * whenever {@code nrc_live=1} notices a change in the properties file.
     *
     * <p>Changing any of the three learning-rate values resets the cache and
     * restarts the schedule (see {@code nrcGiConfigure}), so "rate A for N
     * frames, then rate B" is two comparable runs instead of one state shaped by
     * both.
     *
     * @param enabled      0 or 1 (only effective together with rt_shadows=1)
     * @param resDiv       render pixels per grid sample (2 = quarter resolution)
     * @param trainSamples training samples traced per training frame
     * @param trainEvery   frames between TRAINING dispatches
     * @param holdout      held-out samples used for the error metric
     * @param debugView    1 = composite shows predicted radiance directly
     * @param gain         indirect-light gain multiplier
     * @param albedo       constant diffuse albedo handed to the network
     * @param roughness    constant perceptual roughness handed to the network
     * @param learningRate 0 = keep the provider's own rate; else the base rate
     * @param lrHalfLife   training frames per halving of the rate (0 = constant)
     * @param lrFloor      lowest fraction of the base rate (0.05 = 5%)
     * @param bboxSnap     quantise the scene box to this many blocks (0 = off)
     * @param resetBbox    reset when the box moves an input by more than this
     *                     (normalised units, 0.05 = 5% of the box)
     * @param resetCamera  reset when the camera translates more than this (blocks)
     * @param resetSun     reset when the sun jumps more than this (degrees)
     * @param resetCooldown minimum frames between two resets
     * @param giFraction   fraction of the image's energy the GI term replaces
     *                     (0.35 = the composite removes 35% of the flat lighting
     *                     and adds the prediction in its place; gain 0 disables)
     * @param giMaskDepth  bilateral-upsample relative depth tolerance (0.06 = 6%)
     * @param giMaskNormal bilateral-upsample normal threshold (dot)
     * @param displayGamma gamma of the composited colour; the composite inverts
     *                     it, adds in linear light and re-encodes (2.2 = sRGB-ish)
     * @param albedoPrior  mean albedo the illuminant calibration targets
     */
    public static native void dx12NrcConfigure(int enabled, int resDiv,
        int trainSamples, int trainEvery, int holdout, int debugView,
        float gain, float albedo, float roughness,
        float learningRate, int lrHalfLife, float lrFloor,
        float bboxSnap, float resetBbox, float resetCamera, float resetSun,
        int resetCooldown, float giFraction, float giMaskDepth,
        float giMaskNormal, float displayGamma, float albedoPrior);

    /**
     * Start creating the ffx context on a worker thread. The first context in a
     * process costs ~20 s of driver shader compile, so this must happen once,
     * early, and never on a frame.
     */
    public static native boolean dx12NrcPrewarm(int width, int height);

    /** Allocate buffers + compile the NRC kernels for this render size. */
    public static native boolean dx12NrcEnsure(int width, int height);

    /**
     * Record one whole NRC frame: emit inputs, trace targets, inference +
     * training, write the predicted radiance into {@code predTex}, then build
     * the full-resolution composite terms into {@code giTex}
     * (rgb = linear radiance to add, a = attenuation of what was there) from
     * {@code sceneColor}.
     */
    public static native boolean dx12NrcFrame(long ctx, long depthView,
        long predTex, long giTex, long sceneColor, float[] camera, int width,
        int height);

    public static native String dx12NrcStatus();

    /**
     * Non-blocking diagnostics; null when no fresh readback is ready.
     * [0..16] as before, then the GI composite accounting:
     * [17] measured ratio, [18] kAmb, [19] kSun,
     * [20..27] term/scene pairs for flat-lit, shadow, side, corner,
     * [28] mean scene (up-facing lit), [29] mean scene (up-facing shadowed),
     * [30] calibration samples, [31] calibration groups.
     */
    public static native float[] dx12NrcDiag();

    /**
     * The composite blend (0 = untouched image, 1 = calibrated).  The
     * scene-unit conversion of the prediction is measured on the GPU, so this
     * is a plain blend knob and not an "albedo * gain" multiplier.
     */
    public static native float dx12NrcIndirectGain();

    public static native void dx12NrcShutdown();


    /** Create a texture; returns a native handle (long = Dx12Object*). */
    public static native long dx12CreateTexture(int usage, int format, int width,
        int height, int depthOrLayers, int mipLevels);

    /** Create a buffer; returns a native handle (long = Dx12Object*). */
    public static native long dx12CreateBuffer(int usage, long size);

    /** Create a sampler; returns a native handle (long = Dx12Object*). */
    public static native long dx12CreateSampler(int addressU, int addressV, int minFilter,
        int magFilter, int maxAnisotropy, float maxLod);

    /** Create a texture view; returns a native handle (long = Dx12Object*). */
    public static native long dx12CreateTextureView(long textureHandle, int baseMipLevel, int mipLevels);

    /** Destroy a native resource created by one of the dx12Create* methods. */
    public static native void dx12DestroyResource(long handle);

    /**
     * Map a buffer region; returns a direct ByteBuffer over the mapped memory.
     * Must be paired with {@link #dx12UnmapBuffer}.
     */
    public static native ByteBuffer dx12MapBuffer(long bufferHandle, long offset, long length,
        boolean read, boolean write);

    /** Unmap a previously mapped buffer. */
    public static native void dx12UnmapBuffer(long bufferHandle);

    // -----------------------------------------------------------------------
    // P3: command layer
    // -----------------------------------------------------------------------

    /** Query the GPU timestamp frequency (ticks per second; 0 if unknown). */
    public static native long dx12GetTimestampFrequency();

    /** Create a command context (CommandContext*); returns the native handle. */
    public static native long dx12CreateCommandEncoder();

    /** Destroy a command context created by {@link #dx12CreateCommandEncoder}. */
    public static native void dx12DestroyCommandEncoder(long ctx);

    /** Begin recording on the current command list (resets its allocator). */
    public static native void dx12BeginCommandList(long ctx);

    /**
     * Begin recording with explicit GPU wait: blocks until the queue fence
     * reaches {@code waitForValue} before resetting the allocator.
     * Use this from the main thread when the async worker has already submitted
     * the previous frame (aligned with official Vulkan double-buffered submit).
     * Pass 0 to skip waiting (compatible with single-threaded / one-shot paths).
     */
    public static native void dx12BeginCommandListWithWait(long ctx, long waitForValue);

    /** Close the current command list. */
    public static native void dx12EndCommandList(long ctx);

    /**
     * Submit the recorded command list: ExecuteCommandLists + Signal(fence,
     * ++value). Non-blocking (GPU async); the fence value is recorded per-backbuffer
     * so acquireSurface can wait only when reusing a buffer still in use by GPU.
     * Returns the fence value of this submit.
     */
    public static native long dx12Submit(long ctx);

    /** Wait until the fence reaches {@code value}; returns true on completion. */
    public static native boolean dx12WaitForFence(long ctx, long value, long timeoutNs);

    /** Current fence value of the context (for createFence). */
    public static native long dx12GetFenceValue(long ctx);

    // -----------------------------------------------------------------------
    // P33 asyncï¼šç‹¬ç«‹æ¸²æŸ“çº¿ç¨‹ï¼ˆæ¸²æŸ“å·¥ä½œä»Žä¸»çº¿ç¨‹å‰¥ç¦»ï¼‰
    // -----------------------------------------------------------------------

    /**
     * å¯åŠ¨ç‹¬ç«‹æ¸²æŸ“çº¿ç¨‹ã€‚workerCount ç›®å‰å¿½ç•¥ï¼ˆå•çº¿ç¨‹æ¸²æŸ“çº¿ç¨‹ï¼‰ã€‚
     * å¿…é¡»åœ¨ createCommandEncoder ä¹‹å‰è°ƒç”¨ã€‚
     */
    public static native void dx12InitAsyncRenderer(int workerCount);

    /** é”€æ¯ç‹¬ç«‹æ¸²æŸ“çº¿ç¨‹ï¼Œé‡Šæ”¾æ‰€æœ‰äº‹ä»¶å¥æŸ„ã€‚ */
    public static native void dx12DestroyAsyncRenderer();

    /**
     * éžé˜»å¡žï¼šè¯·æ±‚æ¸²æŸ“çº¿ç¨‹å¼€å§‹ä¸‹ä¸€å¸§ã€‚
     * è¿”å›ž true = æˆåŠŸæŽ’é˜Ÿï¼ˆæ¸²æŸ“çº¿ç¨‹ä¼šéšåŽ acquireSurface + ç­‰ GPU + å‘ RECORDING_READY ä¿¡å·ï¼‰ã€‚
     * è¿”å›ž false = ä¸Šä¸€å¸§å°šæœªå¤„ç†å®Œï¼ˆä¸åº”è¿žç»­è°ƒç”¨ï¼‰ã€‚
     */
    public static native boolean dx12AsyncRenderBeginFrame(long ctx);

    /**
     * éžé˜»å¡žï¼šæŸ¥è¯¢æ¸²æŸ“çº¿ç¨‹æ˜¯å¦å·²åˆ°è¾¾ "recording ready" é˜¶æ®µã€‚
     * è¿”å›ž true è¡¨ç¤ºä¸»çº¿ç¨‹å¯ä»¥ç«‹å³å¼€å§‹ push ç»˜åˆ¶å‘½ä»¤ã€‚
     */
    public static native boolean dx12AsyncRenderIsRecordingReady(long ctx);

    /**
     * é˜»å¡žï¼šç­‰å¾…æ¸²æŸ“çº¿ç¨‹åˆ°è¾¾ "recording ready" é˜¶æ®µï¼ˆæˆ–è¶…æ—¶ï¼‰ã€‚
     * å–ä»£ä¸»çº¿ç¨‹çš„ sleep(1) è½®è¯¢â€”â€”è¯¥è½®è¯¢æ¯å¸§å¼•å…¥ ~1ms çš„è°ƒåº¦å™¨ä¼‘çœ å¼€é”€ï¼Œ
     * ç›´æŽ¥è½åœ¨å¸§å…³é”®è·¯å¾„ä¸Šã€‚æ­£å¸¸æƒ…å†µæœ¬ç­‰å¾…ä¸ºå¾®ç§’çº§ã€‚
     */
    public static native boolean dx12AsyncRenderWaitRecordingReady(long ctx, long timeoutMs);

    /**
     * é˜»å¡žï¼šç­‰åˆ°æœ¬å¸§æäº¤å®Œæˆï¼ˆæˆ–è¶…æ—¶ï¼‰ã€‚
     * æ¸²æŸ“çº¿ç¨‹åœ¨ acquireSurface â†’ ç­‰ GPU â†’ beginCommandList â†’ æ”¶åˆ° COMMANDS_READY â†’
     * end + submit + present â†’ å‘ SUBMIT_DONE ä¿¡å·åŽè¿”å›žã€‚
     */
    public static native boolean dx12AsyncRenderWaitComplete(long ctx, long timeoutMs);

    /**
     * ä¸»çº¿ç¨‹é€šçŸ¥æ¸²æŸ“çº¿ç¨‹ï¼šæ‰€æœ‰å‘½ä»¤å·²å½•åˆ¶å®Œæ¯•ï¼ˆè®¾ç½® gEvtCommandsReady äº‹ä»¶ï¼‰ã€‚
     * å¿…é¡»åœ¨ dx12AsyncRenderIsRecordingReady è¿”å›ž true åŽè°ƒç”¨ã€‚
     * @return true è¡¨ç¤ºæˆåŠŸå‘é€ä¿¡å·ï¼Œfalse è¡¨ç¤ºæ¸²æŸ“çº¿ç¨‹å°šæœªåˆ°è¾¾å¯æŽ¥æ”¶çŠ¶æ€ã€‚
     */
    public static native boolean dx12AsyncSendCommandsReady(long ctx);

    /** ä¸»åŠ¨æ¸…é™¤ gAsyncRenderCtxï¼ˆä¾› Java ä¾§ P41 è¶…æ—¶é™çº§æ—¶åŒæ­¥è°ƒç”¨ï¼‰ã€‚ */
    public static native void dx12ClearAsyncRenderCtx();

    // -----------------------------------------------------------------------
    // P33 asyncï¼šå¹¶è¡Œ bundle å½•åˆ¶åŸºç¡€è®¾æ–½ï¼ˆworker pool + åˆ†åŒºæè¿°ç¬¦å †ï¼‰
    //
    // è®¾è®¡ï¼šä¸»å‘½ä»¤åˆ—è¡¨ä»ç”±çŽ°æœ‰æ¸²æŸ“çº¿ç¨‹æµæ°´çº¿å½•åˆ¶ï¼ˆrender pass èµ·æ­¢ã€clearã€
    // copyã€barrierã€viewport/scissor éƒ½åœ¨ä¸»åˆ—è¡¨ä¸Šï¼‰ï¼›åªæœ‰åŒä¸€ pass + åŒä¸€ PSO
    // + åŒä¸€ scissor ä¸‹çš„å¯†é›† draw æ®µï¼ˆå¦‚åœ°å½¢åŒºå—ï¼‰æ‰ç”± worker å¹¶è¡Œå½•åˆ¶æˆ
    // D3D12 BUNDLEï¼Œå†æŒ‰åŽŸé¡ºåºåœ¨ä¸»åˆ—è¡¨ä¸Š ExecuteBundle å›žæ”¾ã€‚
    //
    // çº¦æŸï¼ˆD3D12 bundle é™åˆ¶ï¼‰ï¼šbundle å†…ç¦æ­¢ Clear/Copy/ResourceBarrier/
    // OMSetRenderTargets/RSSetViewport/RSSetScissorRects/SetDescriptorHeapsï¼Œ
    // å› æ­¤è¿™äº›å¿…é¡»åœ¨ä¸»åˆ—è¡¨ä¸Šæå‰å®Œæˆï¼ˆè§ dx12AsyncPrepareCBVBuffersï¼‰ã€‚
    // -----------------------------------------------------------------------

    /** å½“å‰å¸§çš„ drawHeap æ®µå·ï¼ˆ= fenceValue % 4ï¼‰ï¼Œç”¨äºŽå¯¹é½ worker æè¿°ç¬¦åŒºåŸŸã€‚ */
    public static native int dx12AsyncCurrentFrameSlot(long ctx);

    /** å½“å‰å¸§çš„åŽŸå§‹å¸§å·ï¼ˆ= ctx->fenceValueï¼‰ï¼Œç”¨äºŽ bundle allocator çš„å¸§æ§½è½®è½¬ã€‚ */
    public static native long dx12AsyncCurrentFrameValue(long ctx);

    /**
     * åˆ›å»ºåˆ†åŒºæè¿°ç¬¦åˆ†é…å™¨ï¼šæŠŠ drawHeap æŒ‰ (frameSlot, worker) åˆ‡æˆäº’ä¸ç›¸äº¤çš„
     * åŒºåŸŸï¼Œä¾› worker å¹¶å‘å†™çž¬æ—¶ CBV/SRVã€‚åŒæ—¶æŠŠåŒæ­¥ ring çš„å¯ç”¨å®¹é‡æ”¶çª„åˆ°
     * æ¯æ®µèµ·å§‹çš„ä¿ç•™æ§½ä½æ•°ã€‚å¤±è´¥è¿”å›ž 0ã€‚
     */
    public static native long dx12AsyncDescriptorCreate(int workerCount);

    /** é”€æ¯åˆ†åŒºæè¿°ç¬¦åˆ†é…å™¨ï¼Œå¹¶æ¢å¤åŒæ­¥ ring å¯ç”¨æ•´æ®µ drawHeapã€‚ */
    public static native void dx12AsyncDescriptorDestroy(long alloc);

    /** (frameSlot, worker) åŒºåŸŸçš„ç»å¯¹èµ·å§‹æ§½ä½ï¼›è¶Šç•Œè¿”å›ž -1ã€‚ */
    public static native int dx12AsyncDescriptorRegionBase(long alloc, int frameSlot, int worker);

    /** åœ¨åŒºåŸŸå†…åŽŸå­åˆ†é… count ä¸ªè¿žç»­æ§½ä½ï¼›åŒºåŸŸè€—å°½è¿”å›ž -1ã€‚ */
    public static native int dx12AsyncDescriptorAllocate(long alloc, int frameSlot, int worker, int count);

    /** å¸§è¾¹ç•Œï¼šæ¸…é›¶è¯¥å¸§æ§½ä¸‹æ‰€æœ‰ worker çš„åˆ†é…æ¸¸æ ‡ï¼ˆé¡»ç­‰è¯¥å¸§ GPU å·¥ä½œå®Œæˆï¼‰ã€‚ */
    public static native void dx12AsyncDescriptorResetFrame(long alloc, int frameSlot);

    /** ç»å¯¹æ§½ä½çš„ GPU å¥æŸ„ï¼ˆä¾› SetGraphicsRootDescriptorTableï¼‰ã€‚ */
    public static native long dx12AsyncDescriptorGpuHandle(long alloc, int slot);

    /** æŠŠ buffer[offset, offset+size) å†™ä¸ºå¸¸é‡ç¼“å†²è§†å›¾åˆ° slotã€‚ */
    public static native boolean dx12AsyncDescriptorWriteCBV(long alloc, int slot,
        long buffer, long offset, long size);

    /** æŠŠå·²å­˜åœ¨çš„çº¹ç†è§†å›¾æè¿°ç¬¦å¤åˆ¶åˆ° slotã€‚ */
    public static native boolean dx12AsyncDescriptorWriteSRV(long alloc, int slot, long view);

    /** åˆ›å»º bundle å½•åˆ¶å™¨æ± ï¼ˆæ¯ worker ä¸€ä¸ª BUNDLE allocator + command listï¼‰ã€‚å¤±è´¥è¿”å›ž 0ã€‚ */
    public static native long dx12AsyncBundlePoolCreate(int workerCount);

    /** é”€æ¯ bundle å½•åˆ¶å™¨æ± ã€‚ */
    public static native void dx12AsyncBundlePoolDestroy(long pool);

    /**
     * å¼€å§‹å½•åˆ¶ worker çš„ bundleã€‚frameSlot é¡»ä¸º fenceValue % 4ï¼›frameValue ä¸ºåŽŸå§‹å¸§å·ï¼Œ
     * ç”¨äºŽåœ¨åŒä¸€å¸§å†…ä¸ºæ¯ä¸€æ‰¹ drawMultipleIndexed é€‰ä¸€ä¸ªç‹¬ç«‹çš„ allocator æ§½ä½
     * ï¼ˆå·² ExecuteBundle çš„ bundle åœ¨çˆ¶åˆ—è¡¨æ‰§è¡Œå®Œæˆå‰ä¸èƒ½è¢« Resetï¼‰ã€‚åŒä¸€å¸§å†…æ‰¹æ¬¡
     * è¶…å‡ºä¸Šé™æ—¶è¿”å›ž falseï¼Œè°ƒç”¨æ–¹é€€å›žä¸²è¡Œå½•åˆ¶ã€‚
     */
    public static native boolean dx12AsyncBundleBegin(long pool, int worker, int frameSlot, long frameValue);

    /** ç»“æŸå½•åˆ¶ï¼Œè¿”å›ž bundle å‘½ä»¤åˆ—è¡¨å¥æŸ„ï¼ˆå¤±è´¥è¿”å›ž 0ï¼‰ã€‚ */
    public static native long dx12AsyncBundleEnd(long pool, int worker);

    /** åœ¨ bundle å†…ç»‘å®šç®¡çº¿ï¼ˆå« root signature + primitive topologyï¼‰ã€‚ */
    public static native boolean dx12AsyncBundleSetPipelineState(long pool, int worker,
        long pipeline, boolean hasDepth);

    /** åœ¨ bundle å†…ç»‘å®šæ ¹æè¿°ç¬¦è¡¨ slot = gpuHandleã€‚ */
    public static native boolean dx12AsyncBundleSetDescriptorTable(long pool, int worker,
        int slot, long gpuHandle);

    /** åœ¨ bundle å†…ç»‘å®šé¡¶ç‚¹ç¼“å†²ã€‚ */
    public static native boolean dx12AsyncBundleSetVertexBuffer(long pool, int worker,
        int slot, long buffer, long offset, int stride);

    /** åœ¨ bundle å†…ç»‘å®šç´¢å¼•ç¼“å†²ï¼ˆindexTypeï¼š0=SHORTï¼Œ1=INTï¼‰ã€‚ */
    public static native boolean dx12AsyncBundleSetIndexBuffer(long pool, int worker,
        long buffer, int indexType);

    /** åœ¨ bundle å†…å½•åˆ¶ DrawIndexedInstancedã€‚ */
    public static native boolean dx12AsyncBundleDrawIndexed(long pool, int worker,
        int indexCount, int instanceCount, int firstIndex, int baseVertex, int firstInstance);

    /** åœ¨ bundle å†…å½•åˆ¶ DrawInstancedã€‚ */
    public static native boolean dx12AsyncBundleDraw(long pool, int worker,
        int vertexCount, int instanceCount, int firstVertex, int firstInstance);

    /** åœ¨ bundle å†…å½•åˆ¶ DrawIndexedIndirectï¼ˆä½¿ç”¨è®¾å¤‡çº§ command signatureï¼‰ã€‚ */
    public static native boolean dx12AsyncBundleDrawIndexedIndirect(long pool, int worker,
        long commands, long offset, int drawCount);

    /**
     * P57ï¼šæŠŠ worker åˆ†åŒºå†…æ¯ä¸ª draw çš„ã€Œå†™ bc ä¸ªæè¿°ç¬¦ â†’ å– GPU å¥æŸ„ â†’ æ ¹æè¿°ç¬¦è¡¨ â†’
     * ç´¢å¼•ç¼“å†² â†’ é¡¶ç‚¹ç¼“å†² â†’ DrawIndexedInstanced(1)ã€åˆå¹¶ä¸ºå•æ¬¡ JNI è°ƒç”¨ã€‚draw ç´¢å¼•
     * ä»¥å…¨å±€ {@code d = startDraw + i} å–æ•°ç»„ï¼ˆbBuf/bView ç­‰æŒ‰ {@code d*bc + j} ç´¢å¼•ï¼‰ï¼Œ
     * æè¿°ç¬¦æ§½ä½ä¸º {@code baseSlot + i*bc}ã€‚ä»»ä½•å‚æ•°éžæ³•è¿”å›ž falseï¼Œè°ƒç”¨æ–¹å›žé€€ä¸²è¡Œã€‚
     */
    public static native boolean dx12AsyncBundleRecordPartition(
        long alloc, long pool, int worker,
        int baseSlot, int bc, int startDraw, int count,
        int[] bType,
        long[] bBuf, long[] bOff, long[] bLen, long[] bView,
        long[] idxBuf, int[] idxType, int[] idxCount, int[] firstIdx, int[] baseVert,
        int[] vbSlot, long[] vbBuf, long[] vbOff, int[] vbStride);

    /**
     * P59ï¼šå½“ä¸€æ‰¹ draw çš„ç»‘å®šå®Œå…¨ä¸€è‡´æ—¶ï¼Œæè¿°ç¬¦å—åªå†™ä¸€ä»½ã€‚æè¿°ç¬¦æ•°ç»„åªè¯»å–å‰
     * {@code bc} é¡¹ï¼ˆdraw 0 çš„å—ï¼‰ï¼Œæ ¹æè¿°ç¬¦è¡¨ä¹Ÿåªè®¾ä¸€æ¬¡ï¼›éšåŽå¯¹æ¯ä¸ª draw ä»…ä¸‹å‘
     * ç´¢å¼•/é¡¶ç‚¹ç¼“å†² + DrawIndexedInstanced(1)ã€‚ç›¸æ¯” {@link #dx12AsyncBundleRecordPartition}
     * æ¯ draw çœæŽ‰ bc æ¬¡æè¿°ç¬¦å†™ä¸Žä¸€æ¬¡æ ¹è¡¨å†™ã€‚
     */
    public static native boolean dx12AsyncBundleRecordPartitionShared(
        long alloc, long pool, int worker,
        int baseSlot, int bc, int startDraw, int count,
        int[] bType,
        long[] bBuf, long[] bOff, long[] bLen, long[] bView,
        long[] idxBuf, int[] idxType, int[] idxCount, int[] firstIdx, int[] baseVert,
        int[] vbSlot, long[] vbBuf, long[] vbOff, int[] vbStride);

    /** åœ¨æ—¢æœ‰ï¼ˆä¸»ï¼‰å‘½ä»¤åˆ—è¡¨ä¸ŠæŒ‰é¡ºåºå›žæ”¾ä¸€ä¸ª bundleã€‚ */
    public static native boolean dx12ExecuteBundle(long ctx, long bundle);

    /**
     * åœ¨æ´¾å‘ bundle ä¹‹å‰ï¼ŒæŠŠè¿™ä¸€æ‰¹ draw ç”¨åˆ°çš„ CBV ç¼“å†²åœ¨ä¸»åˆ—è¡¨ä¸Šè¿‡æ¸¡åˆ°
     * VERTEX_AND_CONSTANT_BUFFERï¼ˆbundle å†…ç¦æ­¢ ResourceBarrierï¼‰ã€‚
     * é¡¶ç‚¹ç¼“å†²çš„ç›®æ ‡çŠ¶æ€ä¸Žæ­¤ç›¸åŒï¼Œæ•…ä¸€å¹¶ä¼ å…¥æœ¬æ–¹æ³•ã€‚
     */
    public static native boolean dx12AsyncPrepareCBVBuffers(long ctx, long[] buffers);

    /**
     * åœ¨æ´¾å‘ bundle ä¹‹å‰ï¼ŒæŠŠè¿™ä¸€æ‰¹ draw çš„ç´¢å¼•ç¼“å†²åœ¨ä¸»åˆ—è¡¨ä¸Šè¿‡æ¸¡åˆ°
     * INDEX_BUFFERï¼ˆbundle å†…ç¦æ­¢ ResourceBarrierï¼‰ã€‚
     */
    public static native boolean dx12AsyncPrepareIndexBuffers(long ctx, long[] buffers);

    /**
     * åœ¨æ´¾å‘ bundle ä¹‹å‰ï¼ŒæŠŠè¿™ä¸€æ‰¹ draw é‡‡æ ·ç”¨åˆ°çš„çº¹ç†è§†å›¾åœ¨ä¸»åˆ—è¡¨ä¸Šè¿‡æ¸¡åˆ°
     * SHADER_RESOURCEï¼ˆbundle å†…ç¦æ­¢ ResourceBarrierï¼‰ã€‚
     */
    public static native boolean dx12AsyncPrepareTextureViews(long ctx, long[] views);

    /** åˆ›å»ºä¸»å‘½ä»¤åˆ—è¡¨æ‰§è¡Œå™¨ï¼ˆè‡ªå¸¦ kFramesInFlight ç»„ allocator/list + fenceï¼‰ã€‚å¤±è´¥è¿”å›ž 0ã€‚ */
    public static native long dx12AsyncExecutorCreate();

    /** é”€æ¯ä¸»å‘½ä»¤åˆ—è¡¨æ‰§è¡Œå™¨ã€‚ */
    public static native void dx12AsyncExecutorDestroy(long exec);

    /** éžé˜»å¡žå¼€å§‹ä¸€å¸§ï¼›ä¸Šä¸€å¸§æœªå®Œæˆæ—¶è¿”å›ž falseï¼ˆè°ƒç”¨æ–¹è·³è¿‡æœ¬å¸§ï¼‰ã€‚ */
    public static native boolean dx12AsyncExecutorTryBeginFrame(long exec);

    /** èšåˆä¸€ä¸ªå¾…å›žæ”¾çš„ bundleï¼ˆä¿æŒåŠ å…¥é¡ºåºï¼‰ã€‚ */
    public static native boolean dx12AsyncExecutorAddBundle(long exec, long bundle);

    /** åœ¨ä¸»åˆ—è¡¨ä¸Šæ·»åŠ èµ„æºè¿‡æ¸¡ï¼ˆbundle å†…ç¦æ­¢ barrierï¼‰ã€‚ */
    public static native boolean dx12AsyncExecutorAddTransition(long exec, long object,
        int stateBefore, int stateAfter);

    /** å…³é—­å¹¶æäº¤æœ¬å¸§ï¼›è¿”å›žæœ¬æ¬¡æäº¤çš„ fence å€¼ï¼ˆå¤±è´¥è¿”å›ž 0ï¼‰ã€‚ */
    public static native long dx12AsyncExecutorEndFrame(long exec);

    /** æœ€è¿‘ä¸€æ¬¡æäº¤çš„ fence å€¼ã€‚ */
    public static native long dx12AsyncExecutorLastFenceValue(long exec);

    /** æ˜¯å¦æœ‰å¸§æ­£åœ¨å½•åˆ¶ä¸­ã€‚ */
    public static native boolean dx12AsyncExecutorIsFrameInProgress(long exec);

    /** é˜»å¡žç­‰å¾…æŒ‡å®š fence å€¼è¾¾æˆï¼ˆtimeoutMs==0 è¡¨ç¤ºæ— é™ç­‰å¾…ï¼‰ã€‚ */
    public static native boolean dx12AsyncExecutorWaitFrame(long exec, long fenceValue, long timeoutMs);

    // -----------------------------------------------------------------------
    // P33 asyncï¼šFence ç®¡ç†å™¨ï¼ˆSetEventOnCompletion + ç›‘æŽ§çº¿ç¨‹ï¼Œéžè½®è¯¢ï¼‰
    // -----------------------------------------------------------------------

    /** åˆ›å»º fence ç®¡ç†å™¨ï¼ˆå†…éƒ¨ ID3D12Fence + ç›‘æŽ§çº¿ç¨‹ï¼‰ã€‚å¤±è´¥è¿”å›ž 0ã€‚ */
    public static native long dx12AsyncFenceCreate();

    /** é”€æ¯ fence ç®¡ç†å™¨ã€‚ */
    public static native void dx12AsyncFenceDestroy(long mgr);

    /** queue->Signal(fence, value)ã€‚ */
    public static native boolean dx12AsyncFenceSignal(long mgr, long value);

    /** é˜»å¡žç­‰å¾… fence è¾¾åˆ° valueï¼ˆtimeoutMs==0 è¡¨ç¤ºæ— é™ç­‰å¾…ï¼‰ã€‚ */
    public static native boolean dx12AsyncFenceWait(long mgr, long value, long timeoutMs);

    /** éžé˜»å¡žæŸ¥è¯¢ fence æ˜¯å¦å·²è¾¾ valueã€‚ */
    public static native boolean dx12AsyncFenceIsComplete(long mgr, long value);

    /**
     * ç™»è®°å®Œæˆå›žè°ƒï¼šfence è¾¾åˆ° value æ—¶åœ¨ç›‘æŽ§çº¿ç¨‹å›žè°ƒ
     * {@link Dx12FenceCallback#onFenceComplete(long, boolean)}ï¼ˆtimeoutMs==0 è¡¨ç¤ºæ— è¶…æ—¶ï¼‰ã€‚
     * å›žè°ƒåœ¨é”å¤–è°ƒç”¨ï¼Œå…è®¸å›žè°ƒå†…å†æ¬¡æ³¨å†Œ/æ³¨é”€ã€‚
     */
    public static native boolean dx12AsyncFenceRegisterCallback(long mgr, long value,
        Dx12FenceCallback callback, long timeoutMs);


    /** æŸ¥è¯¢å½“å‰ command context çš„å‘½ä»¤åˆ—è¡¨æ˜¯å¦å¤„äºŽæ‰“å¼€å½•åˆ¶çŠ¶æ€ã€‚ */
    public static native boolean dx12IsListOpen(long ctx);

    /** Read the GPU timestamp now (blocking). */
    public static native long dx12GetTimestampNow(long ctx);

    /** Record a buffer->buffer copy (CopyBufferRegion) into the command list. */
    public static native void dx12CopyBuffer(long ctx, long src, long srcOffset,
        long dst, long dstOffset, long size);

    /**
     * Upload {@code width*height} tightly-packed texels from a staging buffer
     * into a texture sub-region (writeToTexture).
     */
    public static native void dx12WriteToTexture(long ctx, long stagingBuf,
        long stagingOffset, int width, int height, long dstTex, int mip, int layer,
        int dstX, int dstY);

    /** Copy a sub-region of a (possibly padded) source buffer into a texture. */
    public static native void dx12CopyBufferToTexture(long ctx, long srcBuf,
        long srcOffset, int srcWidth, int srcHeight, long dstTex, int mip, int layer,
        int dstX, int dstY, int w, int h);

    /** Copy a texture sub-region into a readback buffer (row pitch is 256-aligned). */
    public static native void dx12CopyTextureToBuffer(long ctx, long srcTex,
        int mip, int layer, int srcX, int srcY, int w, int h, long dstBuf,
        long dstOffset);

    /** Copy a texture sub-region into another texture. */
    public static native void dx12CopyTextureToTexture(long ctx, long srcTex,
        long dstTex, int mip, int layer, int srcX, int srcY, int dstX, int dstY,
        int w, int h);

    /** Record a full-texture color clear (RENDER_ATTACHMENT texture). */
    public static native void dx12ClearColorTexture(long ctx, long texture,
        float r, float g, float b, float a);

    /** Record a full-texture depth clear. */
    public static native void dx12ClearDepthTexture(long ctx, long texture, double depth);

    /**
     * Record a rectangular-region color clear (GuiItemAtlas æ§½ä½ STALE é‡ç»˜å‰
     * åªæ¸…è¯¥æ§½ä½åŒºåŸŸï¼ŒåŽŸå®žçŽ°å¿½ç•¥ region æ•´å›¾æ¸…ç©ºå¯¼è‡´ç¿»é¡µåŽå…¶å®ƒç‰©å“æ¶ˆå¤±)ã€‚
     * åæ ‡ = æ¸²æŸ“ç›®æ ‡åƒç´ ç©ºé—´ï¼ˆä¸Ž renderArea/scissor åŒçº¦å®šï¼‰ã€‚
     */
    public static native void dx12ClearColorTextureRegion(long ctx, long texture,
        float r, float g, float b, float a, int x, int y, int w, int h);

    /** Record a rectangular-region depth clear (åæ ‡çº¦å®šåŒä¸Š)ã€‚ */
    public static native void dx12ClearDepthTextureRegion(long ctx, long texture,
        double depth, int x, int y, int w, int h);

    /**
     * Begin a render pass: create RTV/DSV descriptors, transition attachments,
     * OMSetRenderTargets, viewport/scissor, optional clears.
     *
     * @param colorTextures   color attachment textures (nulls are skipped)
     * @param colorMips       per-attachment RTV mip slice (TextureAtlas å›¾é›†ä¸Šä¼ å¯¹
     *                        mipViews[level] é€çº§å†™ mipï¼Œå¿…é¡»ç»‘å®šçœŸå®ž mip)
     * @param colorClearFlags per-attachment 0=load / 1=clear
     * @param clearColors     r,g,b,a per attachment (length colorTextures.length * 4)
     * @param depthMip        depth attachment RTV/DSV mip slice (default 0)
     */
    public static native void dx12BeginRenderPass(long ctx, long[] colorTextures,
        int[] colorMips, byte[] colorClearFlags, float[] clearColors, long depthTexture,
        int depthMip, byte depthClearFlag, double depthClearValue, int x, int y, int w, int h);

    /** End the current render pass. */
    public static native void dx12EndRenderPass(long ctx);

    /** Create a timestamp query pool; returns the native handle. */
    public static native long dx12CreateQueryPool(int size);

    /** Destroy a query pool. */
    public static native void dx12DestroyQueryPool(long pool);

    /** Record EndQuery(TIMESTAMP) at {@code index} into the command list. */
    public static native void dx12WriteTimestamp(long ctx, long pool, int index);

    /** Blocking read of one timestamp value. */
    public static native long dx12ReadQueryValue(long pool, int index);

    /** Blocking read of {@code count} timestamps starting at {@code start}. */
    public static native void dx12ReadQueryValues(long pool, int start, int count, long[] out);

    // -----------------------------------------------------------------------
    // P4: graphics pipeline
    // -----------------------------------------------------------------------

    /**
     * Compile an HLSL pair (vs_5_1/ps_5_1) and create a Dx12Pipeline*
     * (root signature + PSOs) from a packed little-endian descriptor buffer.
     *
     * <p>Layout (little-endian):
     * <pre>
     * int vsLen; byte[vsLen]; int psLen; byte[psLen];
     * int colorCount;
     *   per color: int format; byte writeMask; byte blendEnabled;
     *              byte srcColor; byte dstColor; byte colorOp;
     *              byte srcAlpha; byte dstAlpha; byte alphaOp;
     *              (format = -1 => unused slot, DXGI_FORMAT_UNKNOWN)
     * byte hasDepth; if(hasDepth): int depthFormat; byte depthWrite; byte depthCompareOp;
     * int topology; byte cullEnabled; int polygonMode;
     * int inputElementCount;
     *   per element: int location; int binding; int format; int offset;
     *                int stride; int stepRate;
     * int entryCount;
     *   per entry: byte type (0=CBV, 1=SRV+static sampler, 2=SRV); byte register;
     * </pre>
     *
     * <p>æžšä¸¾åºæ•°ä¸ºå®˜æ–¹ MC æžšä¸¾ ordinalï¼štopology = {@code PrimitiveTopology.ordinal()}
     * ï¼ˆLINES=0, DEBUG_LINES=1, DEBUG_LINE_STRIP=2, POINTS=3, TRIANGLES=4,
     * TRIANGLE_STRIP=5, TRIANGLE_FAN=6, QUADS=7ï¼‰ï¼›blend factor/op ä¸Ž
     * depth compare op å‡ä¸º {@code BlendFactor}/{@code BlendOp}/{@code CompareOp}
     * çš„ ordinalï¼›polygonMode = {@code PolygonMode.ordinal()}ï¼ˆFILL=0, WIREFRAME=1ï¼‰ã€‚
     * format = {@code GpuFormat.ordinal()}ã€‚
     *
     * @param desc direct ByteBuffer (LITTLE_ENDIAN), flipped before passing
     * @return native Dx12Pipeline* handle; 0 on failure (error logged natively)
     */
    public static native long dx12CreateGraphicsPipeline(ByteBuffer desc);

    /** Destroy a pipeline created by {@link #dx12CreateGraphicsPipeline}. */
    public static native void dx12DestroyPipeline(long pipeline);

    // -----------------------------------------------------------------------
    // P69: compute pipelineï¼ˆGPU ä¾§å‡ ä½•ç”Ÿæˆï¼‰
    // -----------------------------------------------------------------------

    /**
     * ç”¨ HLSLï¼ˆå…¥å£ mainï¼Œprofile cs_5_1ï¼‰åˆ›å»º compute ç®¡çº¿ã€‚
     *
     * <p>æ ¹ç­¾åå›ºå®šå¸ƒå±€ï¼š{@code b0} = constCount ä¸ª 32bit å¸¸é‡ï¼ˆconstCount==0 æ—¶çœç•¥ï¼‰ï¼Œ
     * éšåŽä¸€å¼ æè¿°ç¬¦è¡¨ = {@code t0..t(srvCount-1)} å† {@code u0..u(uavCount-1)}ã€‚
     *
     * @return native Dx12ComputePipeline* handleï¼›0 è¡¨ç¤ºå¤±è´¥ï¼ˆé”™è¯¯å·²æ‰“åˆ° stderrï¼‰
     */
    public static native long dx12CreateComputePipeline(byte[] cs, int srvCount,
        int uavCount, int constCount);

    /** é”€æ¯ compute ç®¡çº¿ã€‚ */
    public static native void dx12DestroyComputePipeline(long pipeline);

    /**
     * å½•åˆ¶ä¸€æ¬¡ compute dispatchã€‚
     *
     * <p>{@code srv} ä¸Ž {@code uav} å„å››ç»„æ•°ç»„æŒ‰ç´¢å¼•å¯¹é½ï¼ˆbuffer handle / å…ƒç´ åç§» / å…ƒç´ ä¸ªæ•° / å…ƒç´ å­—èŠ‚æ•°ï¼‰ï¼Œ
     * å‡ä¸ºç»“æž„åŒ–ç¼“å†²è§†å›¾ã€‚dispatch ç»“æŸåŽ native ä¼šè‡ªåŠ¨æ¢å¤å›¾å½¢æè¿°ç¬¦å †ã€‚
     *
     * @return null è¡¨ç¤ºæˆåŠŸï¼Œå¦åˆ™ä¸ºé”™è¯¯æè¿°
     */
    public static native String dx12DispatchCompute(long ctx, long pipeline,
        int[] constants, long[] srvBuffers, int[] srvOffsets, int[] srvCounts,
        int[] srvStrides, long[] uavBuffers, int[] uavOffsets, int[] uavCounts,
        int[] uavStrides, int groupX, int groupY, int groupZ);

    // -----------------------------------------------------------------------
    // P5: surface (DXGI swapchain)
    // -----------------------------------------------------------------------

    /**
     * Create a DXGI swapchain for the given native window handle (HWND).
     *
     * @param hwnd native HWND (e.g. from {@code GLFWNativeWin32.glfwGetWin32Window})
     * @return native Dx12Surface* handle; 0 on failure
     */
    public static native long dx12CreateSurface(long hwnd);

    /**
     * Present modes this implementation supports, as {@code GpuSurface.PresentMode}
     * ordinals (IMMEDIATE=0, MAILBOX=1, FIFO=2, FIFO_RELAXED=3). DXGI FLIP
     * supports {IMMEDIATE, FIFO, FIFO_RELAXED}.
     */
    public static native int[] dx12SurfacePresentModes();

    /**
     * ResizeBuffers to {@code width x height} with the given present mode.
     *
     * @return true on success
     */
    public static native boolean dx12ConfigureSurface(long surface, int width,
        int height, int presentMode);

    /** Acquire the next back buffer. @return true on success */
    public static native boolean dx12AcquireSurface(long surface);

    /**
     * Record a copy of {@code texture} into the current back buffer on the
     * given command context's open command list. Source and back buffer must
     * have compatible (same-family) formats.
     */
    public static native void dx12BlitSurface(long ctx, long surface, long texture);

    /**
     * HUD-after-upscaleï¼šæ¯æ¬¡ blit ä¹‹å‰æŽ¨é€ GUI é¢œè‰²çº¹ç†å¥æŸ„ï¼ˆçª—å£åŽŸç”Ÿå°ºå¯¸ï¼‰ã€‚
     * åŽŸç”Ÿå±‚åœ¨ FSR/ä¸–ç•Œå†™å…¥ backbuffer ä¹‹åŽï¼Œç”¨é¢„ä¹˜ alpha æŠŠè¯¥çº¹ç†æ•´å¹…è¦†ç›–ä¸ŠåŽ»ã€‚
     * ä¼  0 è¡¨ç¤ºå…³é—­è¦†ç›–ï¼Œæ­¤æ—¶åŽŸç”Ÿè¡Œä¸ºä¸Žæœªå®žçŽ°è¯¥ç‰¹æ€§æ—¶å®Œå…¨ä¸€è‡´ã€‚
     *
     * @param texture GUI é¢œè‰²çº¹ç†çš„ {@code Dx12GpuTexture.handle()}ï¼ˆ0 = å…³é—­ï¼‰
     * @param width   GUI ç›®æ ‡å®½åº¦ï¼ˆåƒç´ ï¼Œæ—¥å¿—/æ ¡éªŒç”¨ï¼‰
     * @param height  GUI ç›®æ ‡é«˜åº¦ï¼ˆåƒç´ ï¼Œæ—¥å¿—/æ ¡éªŒç”¨ï¼‰
     */
    public static native void dx12SetHudOverlay(long texture, int width, int height);

    /**
     * ä¸Šé‡‡æ ·å‚æ•°æŽ¨é€ï¼ˆæ¸²æŸ“ç¼©æ”¾åŽçš„ blit ä½¿ç”¨ï¼‰ã€‚
     *
     * @param mode      0 = åŒçº¿æ€§ï¼Œ1 = CAS é”åŒ–
     * @param sharpness 0..1 é”åŒ–å¼ºåº¦ï¼ˆä»… mode=1 ç”Ÿæ•ˆï¼‰
     */
    public static native void dx12SetUpscaleParams(int mode, float sharpness);

    /**
     * HDR10 presentation config (Rec.2020 + SMPTE ST 2084 PQ swapchain).
     *
     * <p>Must be pushed before the first surface is created: the native side fixes the
     * swapchain format and DXGI colour space when it creates the swapchain.
     *
     * @param mode            0 = off (SDR R8G8B8A8 swapchain, shipped default),
     *                        1 = auto (HDR10 only when the window's monitor currently reports
     *                        a PQ/scRGB colour space, i.e. Windows HDR is on),
     *                        2 = force (HDR10 even when the monitor reports SDR; probe/testing)
     * @param paperWhiteNits  absolute luminance of SDR white in the HDR10 signal (default 203)
     */
    public static native void dx12SetHdrConfig(int mode, int paperWhiteNits);

    /** One-line native HDR status: mode, display colour space, peak luminance, paper white. */
    public static native String dx12GetHdrStatus();

    /**
     * å¸§ç”Ÿæˆå‚æ•°æŽ¨é€ï¼ˆè‡ªç ”å¸§é—´çº¿æ€§æ’å€¼ï¼Œéž NVIDIA DLSS-Gï¼‰ã€‚
     *
     * @param mode   0 = å…³é—­ï¼Œ1 = å¼€å¯ï¼ˆæ¯ä¸ªçœŸå®žå¸§åŽé¢å¤– present ä¸€å¸§æ’å€¼å¸§ï¼‰
     * @param weight 0..1 æ’å€¼æƒé‡ï¼ˆè¶Šå¤§è¶Šé è¿‘å½“å‰çœŸå®žå¸§ï¼‰
     */
    public static native void dx12SetFrameGenParams(int mode, float weight);

    /**
     * RTX-Remix-style local block lights (Remix port phase 1) - scaffold.
     * Pushes the feature switch and the light cap to the native side; the native
     * side logs the configuration and (in later phases) owns the light buffer.
     *
     * @param enabled  0/1 feature switch ({@code rtx_lights}, shipped default 0)
     * @param maxLights hard cap on collected block lights (0 = native default)
     */
    public static native void dx12RtxLightsConfigure(boolean enabled, int maxLights);

    /**
     * Pushes the packed block-light list (Remix port phase 1). Layout: 8 floats per light -
     * world x, y, z, linear r, g, b, intensity 0..1, range in blocks. No-op unless
     * {@link #dx12RtxLightsConfigure(boolean, int)} enabled the feature.
     *
     * @param count number of valid lights (clamped natively to the configured cap)
     * @param lights packed array of {@code count * 8} floats
     */
    public static native void dx12RtxLightsSet(int count, float[] lights);

    /** LabPBR phase 1b: upload the compact block material table (linear albedo + sidecar flags). */
    public static native void dx12RtxMaterialsSet(int count, int[] blockIds, float[] rgb,
        int[] flags);

    /** Number of block material rows currently stored native-side (verification). */
    public static native int dx12RtxMaterialsCount();

    /** CPU raster of the collected glass triangles; returns covered pixels (-1 = bad input). */
    public static native int dx12RtGlassMask(float[] camera, int width, int height);

    /** LabPBR 1b: upload one section's 16x16x16 block-material id grid. */
    public static native void dx12RtSectionMaterials(long node, int[] ids);

    /** Number of section material grids stored native-side (verification). */
    public static native int dx12RtMaterialSections();

    /** Material id at a world block position (0 = air/unknown); for verification. */
    public static native int dx12RtMaterialAt(int x, int y, int z);

    /** LabPBR 1b reference lookup: {r,g,b,found} linear albedo of the block at a world position. */
    public static native float[] dx12RtxMaterialAlbedoAt(int x, int y, int z);

    /**
     * Diagnostic: writes the current swapchain back buffer to a P6 PPM file. With
     * {@code amd_fg=1} that buffer is the FFX FrameInterpolationSwapchain output, i.e. the frame that
     * was actually presented (rendered or generated). Used to reproduce/analyse FG presentation
     * artifacts without relying on OS window capture.
     *
     * @param surface active surface handle ({@link #dx12GetActiveSurfaceHandle()})
     * @param path absolute path of the PPM to write
     * @return true when the file was written
     */
    public static native boolean dx12DumpSurfaceToPpm(long surface, String path);

    /**
     * Lighting pipeline selector (RTGI radiance pipeline scaffold).
     *
     * @param mode 0 = legacy sun-cone visibility mask (shipped default), 1 = RTGI radiance mode
     *             (multi-light ray-traced direct radiance, denoised in radiance space, linear composite)
     */
    public static native void dx12RtxLightingConfigure(int mode);

    // -----------------------------------------------------------------------
    // Frozen ABI v1: NVIDIA NGX/DLSS and Intel XeSS exports.
    //
    // PRODUCT.md §6 removes these features from the product: the settings surface has no
    // controls and Dx12Config drops the retired keys on load, so no Java code calls the
    // declarations below. They remain only to keep the Java-native symbol set identical to
    // the frozen DLL export table (renderer/docs/ABI.md). Do not add product call sites.
    // -----------------------------------------------------------------------

    /**
     * NGXï¼ˆDLSSï¼‰é…ç½®æŽ¨é€ã€‚è®¾å¤‡åˆ›å»ºåŽè°ƒç”¨ä¸€æ¬¡ï¼›ä¸¤ä¸ª ID éƒ½ä¸ºç©ºæ—¶åŽŸç”Ÿä¾§åªè®°æ—¥å¿—ï¼Œ
     * ä¸äº§ç”Ÿä»»ä½•æ¸²æŸ“å‰¯ä½œç”¨ã€‚
     *
     * @param appId       NVIDIA åˆ†é…çš„ Application IDï¼ˆåè¿›åˆ¶å­—ç¬¦ä¸²ï¼Œå¯ä¸ºç©ºï¼‰
     * @param projectId   Project IDï¼ˆæ—  App ID æ—¶ä½¿ç”¨ï¼Œå¯ä¸ºç©ºï¼‰
     * @param appDataPath NGX æ—¥å¿—/ä¸´æ—¶æ–‡ä»¶ç›®å½•ï¼ˆç©ºå­—ç¬¦ä¸² = è¿›ç¨‹å½“å‰ç›®å½•ï¼‰
     */
    public static native void dx12SetNgxConfig(String appId, String projectId,
        String appDataPath);

    /** è¿”å›žä¸€è¡Œ NGX çŠ¶æ€æ–‡æ¡ˆï¼ˆä¾›è§†é¢‘è®¾ç½®ã€Œå›¾å½¢å¢žå¼ºã€é¡µæ˜¾ç¤ºï¼‰ã€‚ */
    public static native String dx12GetNgxStatus();

    /**
     * DLSS è¶…åˆ† / å¸§ç”Ÿæˆé…ç½®æŽ¨é€ã€‚è¿”å›ž DLSS è¶…åˆ†æ˜¯å¦å¯ç”¨ã€‚
     *
     * @param sr     æ˜¯å¦å¯ç”¨ DLSS è¶…åˆ†
     * @param quality 0=DLAA, 1=Quality, 2=Balanced, 3=Performance,
     *                4=UltraPerformance, 5=Customï¼ˆä½¿ç”¨ render_scaleï¼‰
     * @param preset  0=Default, 10=J, 11=K, 12=L, 13=M
     * @param fg      æ˜¯å¦å¯ç”¨ DLSS å¸§ç”Ÿæˆ
     * @param frames  æ¯ä¸ªçœŸå®žå¸§é¢å¤–ç”Ÿæˆçš„å¸§æ•°ï¼ˆ1..3ï¼‰
     */
    public static native boolean dx12SetDlssConfig(boolean sr, int quality,
        int preset, boolean fg, int frames);

    /** æ¯å¸§å¼€å§‹ï¼šæ¸…ç©ºæ•èŽ·çŠ¶æ€å¹¶æŽ¨è¿›åŽŸç”Ÿå¸§å·ã€‚ */
    public static native void dx12DlssBeginFrame(boolean active,
        boolean notRenderingGameFrames);

    /**
     * ä¸–ç•Œæ¸²æŸ“å®ŒæˆåŽæ•èŽ·æ·±åº¦ä¸Žç›¸æœºçŸ©é˜µï¼Œç”±åŽŸç”Ÿ compute shader ç”Ÿæˆè¿åŠ¨çŸ¢é‡ã€‚
     *
     * @param ctx      å½“å‰å‘½ä»¤ä¸Šä¸‹æ–‡ï¼ˆsharedEncoder çš„ nativeHandleï¼‰
     * @param surface  å½“å‰æ¸¸æˆ surface
     * @param depthTex ä¸»æ¸²æŸ“ç›®æ ‡æ·±åº¦çº¹ç†ï¼ˆDx12GpuTexture.handle()ï¼‰
     * @param data     98 ä¸ª float çš„æ•èŽ·æ•°æ®ï¼ˆå¸ƒå±€è§ ngx_dlss_render.hï¼‰
     * @return true è¡¨ç¤ºæ•èŽ·æˆåŠŸ
     */
    public static native boolean dx12DlssCaptureFrame(long ctx, long surface,
        long depthTex, float[] data);

    /** åœºæ™¯åˆ‡æ¢ / å°ºå¯¸å˜åŒ– / é…ç½®å˜åŒ–ï¼šæ¸…ç©º DLSS æ—¶é—´åŽ†å²ã€‚ */
    public static native void dx12DlssReset();

    public static native boolean dx12DlssIsSrActive();

    public static native boolean dx12DlssIsFgActive();

    public static native boolean dx12DlssIsSrAvailable();

    public static native boolean dx12DlssIsFgAvailable();

    /**
     * XeSS è¶…åˆ†é…ç½®æŽ¨é€ã€‚è¿”å›ž XeSS æ˜¯å¦å¯ç”¨ï¼ˆlibxess.dll å­˜åœ¨ä¸”è®¾å¤‡æ”¯æŒï¼‰ã€‚
     *
     * @param enabled æ˜¯å¦å¯ç”¨ XeSS è¶…åˆ†ï¼ˆä¸Ž DLSS è¶…åˆ†äº’æ–¥ï¼‰
     * @param quality 0=AA, 1=Quality, 2=Balanced, 3=Performance,
     *                4=UltraPerformance
     */
    public static native boolean dx12SetXessConfig(boolean enabled, int quality);

    public static native boolean dx12XessIsAvailable();

    /** XeSS context æ˜¯å¦å·²åˆå§‹åŒ–å®Œæˆï¼ˆJava ä¾§æ®æ­¤å†³å®šæ˜¯å¦æ–½åŠ  jitterï¼‰ã€‚ */
    public static native boolean dx12XessIsActive();

    /** è¿”å›žä¸€è¡Œ XeSS çŠ¶æ€æ–‡æ¡ˆï¼ˆä¾›è§†é¢‘è®¾ç½®ã€Œå›¾å½¢å¢žå¼ºã€é¡µæ˜¾ç¤ºï¼‰ã€‚ */
    public static native String dx12GetXessStatus();

    /** Present the current back buffer (vsync follows the configured mode). */
    public static native void dx12PresentSurface(long surface);

    // -----------------------------------------------------------------------
    // FSR 4 å‘ˆçŽ°è·¯å¾„ï¼ˆpresent-path upscalingï¼‰
    //
    // 26.3 æŠŠä¸–ç•Œç›´æŽ¥æ¸²æŸ“è¿› acquireNextTexture() äº¤å‡ºçš„ swapchain çº¹ç†ï¼Œ
    // blitFromTexture / blitSurface ä¸å†æ˜¯æ¯å¸§å¿…ç»ä¹‹è·¯ï¼ŒæŒ‚åœ¨ blit ä¸Šçš„
    // FSR å› æ­¤æ‹¿ä¸åˆ°æ‰§è¡Œæœºä¼šã€‚è¿™é‡Œæ”¹æŒ‚åœ¨ present ä¹‹å‰ï¼š
    // æŠŠä¸»æ¸²æŸ“ç›®æ ‡ï¼ˆæ¸²æŸ“åˆ†è¾¨çŽ‡ï¼‰è¶…åˆ†åˆ°å…¨åˆ†è¾¨çŽ‡ï¼Œå†ç”»è¿›å½“å‰ back bufferï¼Œ
    // éšåŽçš„ dx12PresentSurface ä¸Šå±çš„å°±æ˜¯è¶…åˆ†ç»“æžœã€‚
    // -----------------------------------------------------------------------

    /**
     * åœ¨ present ä¹‹å‰å°è¯•ä¸€æ¬¡ FSR 4 è¶…åˆ†å¹¶å†™å…¥èƒŒç¼“å†²ã€‚
     *
     * <p>ä»»ä½•å¤±è´¥ï¼ˆDLL ç¼ºå¤±ã€è®¾å¤‡ä¸æ”¯æŒã€å°ºå¯¸å¼‚å¸¸ã€çŠ¶æ€å†²çªï¼‰éƒ½åªå†™è¯Šæ–­æ—¥å¿—å¹¶
     * è¿”å›ž false â€”â€” è°ƒç”¨æ–¹å¿…é¡»ç»§ç»­æ‰§è¡Œæ­£å¸¸çš„ {@link #dx12PresentSurface}ï¼Œå› æ­¤
     * FSR æ°¸è¿œä¸ä¼šè®©å®¢æˆ·ç«¯å˜ç –ã€‚
     *
     * @param ctx      å½“å‰å‘½ä»¤ä¸Šä¸‹æ–‡å¥æŸ„ï¼ˆæ¸¸æˆä¸»åˆ—è¡¨ï¼›0 = ä½¿ç”¨åŽŸç”Ÿä¸“ç”¨ä¸Šä¸‹æ–‡ï¼‰
     * @param surface  å½“å‰ swapchain surface
     * @param colorTex ä¸»æ¸²æŸ“ç›®æ ‡é¢œè‰²çº¹ç†å¥æŸ„ï¼ˆæ¸²æŸ“åˆ†è¾¨çŽ‡ï¼‰
     * @param depthTex ä¸»æ¸²æŸ“ç›®æ ‡æ·±åº¦çº¹ç†å¥æŸ„ï¼ˆ0 = ä½¿ç”¨åˆæˆçš„å¸¸é‡æ·±åº¦ï¼‰
     * @param mvTex    è¿åŠ¨çŸ¢é‡çº¹ç†å¥æŸ„ï¼ˆ0 = æŒ‰åŽŸç”Ÿæ•èŽ·/åˆæˆè§„åˆ™ç”Ÿæˆï¼‰
     * @param renderW  æ¸²æŸ“åˆ†è¾¨çŽ‡å®½ï¼ˆ0 = ç”±é¢œè‰²çº¹ç†æè¿°æŽ¨å¯¼ï¼‰
     * @param renderH  æ¸²æŸ“åˆ†è¾¨çŽ‡é«˜
     * @return true è¡¨ç¤ºèƒŒç¼“å†²å·²ç”± FSR å†™å…¥ï¼ˆè°ƒç”¨æ–¹ç…§å¸¸ presentï¼‰
     */
    public static native boolean dx12Fsr4Present(long ctx, long surface, long colorTex,
        long depthTex, long mvTex, int renderW, int renderH);

    /** FSR 4 context æ˜¯å¦å·²æ¿€æ´»ï¼ˆå·²åˆ›å»ºä¸”é…ç½®å…è®¸ï¼‰ã€‚ */
    public static native boolean dx12Fsr4IsActive();

    /**
     * æŽ¨é€ FSR è¾“å…¥å¥æŸ„ï¼ˆä¸»æ¸²æŸ“ç›®æ ‡çš„æ·±åº¦ + æ¸²æŸ“åˆ†è¾¨çŽ‡ï¼‰ã€‚
     *
     * <p>åŽŸç”Ÿçš„ blit é’©å­åœ¨ {@code endRenderPass} ä¹‹åŽè¿è¡Œï¼Œæ­¤æ—¶æ¸²æŸ“ç›®æ ‡å¼•ç”¨å·²
     * æ¸…ç©ºï¼Œæ‹¿ä¸åˆ°æ·±åº¦ï¼Œå› æ­¤å¿…é¡»ç”± Java ä¾§ï¼ˆ{@code GameRenderer.mainRenderTarget}ï¼‰
     * æ˜¾å¼æŽ¨è¿‡æ¥ã€‚åªåœ¨å¥æŸ„/å°ºå¯¸å˜åŒ–æ—¶è°ƒç”¨ï¼Œé¿å…æ¯å¸§ JNI å¼€é”€ã€‚
     *
     * @param depthTex ä¸»æ¸²æŸ“ç›®æ ‡æ·±åº¦çº¹ç†å¥æŸ„ï¼ˆ0 = æ— ï¼‰
     * @param mvTex    è¿åŠ¨çŸ¢é‡çº¹ç†å¥æŸ„ï¼ˆ0 = ç”±åŽŸç”Ÿä¾§åˆæˆé›¶çŸ¢é‡ï¼‰
     * @param renderW  æ¸²æŸ“åˆ†è¾¨çŽ‡å®½ï¼ˆ0 = ç”±é¢œè‰²çº¹ç†æè¿°æŽ¨å¯¼ï¼‰
     * @param renderH  æ¸²æŸ“åˆ†è¾¨çŽ‡é«˜
     */
    public static native void dx12Fsr4SetPresentInputs(long depthTex, long mvTex,
        int renderW, int renderH);

    /** FSR 4 æ˜¯å¦å¯ç”¨ï¼ˆAMD DLL å·²åŠ è½½ä¸”è®¾å¤‡èƒ½å»º contextï¼›é¦–æ¬¡è°ƒç”¨ä¼šå»º contextï¼‰ã€‚ */
    public static native boolean dx12Fsr4IsAvailable();

    /** ä¸€è¡Œ FSR 4 çŠ¶æ€æ–‡æ¡ˆï¼ˆä¾›è§†é¢‘è®¾ç½®é¡µæ˜¾ç¤ºï¼‰ã€‚ */
    public static native String dx12GetFsr4Status();

    /**
     * FSR 4 é…ç½®æŽ¨é€ã€‚è¿”å›žåŽ {@link #dx12Fsr4IsActive()} ä»¥è¯¥é…ç½®ä¸ºå‡†ã€‚
     *
     * @param enabled æ˜¯å¦å¯ç”¨ FSR 4 è¶…åˆ†
     * @param quality 0=NativeAA, 1=Quality, 2=Balanced, 3=Performance, 4=UltraPerformance
     */
    public static native void dx12Fsr4SetConfig(boolean enabled, int quality);

    /**
     * Push one FidelityFX provider tuning override for the next provider context.
     *
     * <p>{@code effect} selects the provider: {@code 0} = FSR 4 upscaler, {@code 1} = Ray
     * Regeneration denoiser. {@code key} is the key's zero-based ordinal in the SDK's enum order
     * (FSR4: 0 velocity-factor, 1 reactiveness-scale, 2 shading-change-scale,
     * 3 accumulation-added-per-frame, 4 min-disocclusion-accumulation; RayRegen: 0
     * cross-bilateral-normal-strength, 1 stability-bias, 2 max-radiance, 3 radiance-clip-std-k,
     * 4 gaussian-kernel-relaxation, 5 disocclusion-threshold). The debug-view depth-bounds key
     * (6) needs two floats and is not exposed through this single-float setter.
     *
     * <p>A finite {@code value} is validated and clamped by the wrapper and stored as an
     * override; {@code Float.NaN} clears the override so the provider's own default is kept.
     * Values are applied with {@code ffxConfigure} when the provider context is next created
     * (the running context and its GPU work are never touched). Repeating the same value is a
     * no-op, and with no overrides no {@code ffxConfigure} call is made.
     */
    public static native void dx12FfxSetProviderTuning(int effect, int key, float value);

    /**
     * Opt-in asynchronous GPU pass timing (X-033 / INF-01, ABI v2 addition).
     *
     * <p>Only active when the native session was created with environment variable
     * {@code DX12_GPU_TIMING=1}; every other session returns {@code "gpuTiming v1 enabled=0\n"}.
     * The call is a non-blocking poll: it reaps captures whose submission fence has already
     * completed, copies their resolved timestamps from the readback ring and returns the new
     * {@code gpuTiming v1} lines since the previous call (a header line followed by zero or more
     * {@code f seq=... full_us=... <pass>_us=...} lines). It never submits GPU work, waits on a
     * fence or idles the device. Values are microseconds from the direct queue's timestamp
     * frequency; AMD Frame Generation generated frames execute off the app queue and never
     * appear here.
     */
    public static native String dx12GpuTimingPoll();

    /**
     * X-033 follow-up scope selector for {@link #dx12GpuTimingScope}: the Java-emitted main world
     * raster render pass (26.4 descriptor labels {@code "Main"} / {@code "Solid"}). The numeric
     * value is the Java/native contract ({@code TIMING_SCOPE_WORLD_RASTER} in
     * {@code renderer/crates/gpu/src/timing.rs}).
     */
    public static final int GPU_TIMING_SCOPE_WORLD_RASTER = 1;

    /**
     * X-033 follow-up scope selectors for the remaining Java-emitted 26.4 world frame-graph
     * render passes. Each numeric value is the Java/native contract matching a
     * {@code TIMING_SCOPE_WORLD_*} constant in {@code renderer/crates/gpu/src/timing.rs}.
     */
    public static final int GPU_TIMING_SCOPE_WORLD_SKY = 2;
    public static final int GPU_TIMING_SCOPE_WORLD_CLOUDS = 3;
    public static final int GPU_TIMING_SCOPE_WORLD_WATER_MASK = 4;
    public static final int GPU_TIMING_SCOPE_WORLD_OUTLINE = 5;
    public static final int GPU_TIMING_SCOPE_WORLD_SEE_THROUGH = 6;
    public static final int GPU_TIMING_SCOPE_WORLD_ALWAYS_ON_TOP = 7;
    public static final int GPU_TIMING_SCOPE_WORLD_ALWAYS_ON_TOP_DEPTH = 8;

    /**
     * Opt-in GPU timestamp scope around a Java-emitted render pass (X-033 follow-up, ABI v2
     * addition).
     *
     * <p>Called only when {@code DX12_GPU_TIMING=1} at class initialization. {@code begin=true}
     * records the opening timestamp on {@code ctx}'s already-open command list and
     * {@code begin=false} records the closing one; both are no-ops when the native session was
     * created without {@code DX12_GPU_TIMING=1}, for an unknown scope selector or for an
     * unknown/closed encoder. The export never submits, waits or throws. Scope {@code 1}
     * ({@link #GPU_TIMING_SCOPE_WORLD_RASTER}) maps to the {@code world_raster} report label;
     * scopes {@code 2}..{@code 8} map to {@code world_sky}, {@code world_clouds},
     * {@code world_water_mask}, {@code world_outline}, {@code world_see_through},
     * {@code world_always_on_top} and {@code world_always_on_top_depth}.
     */
    public static native void dx12GpuTimingScope(long ctx, int scope, boolean begin);

    // ------------------------------------------------------------------
    // AMD FSR Frame Generation 4.0.2ï¼ˆffx-api swapchain å˜ä½“ï¼‰
    // ------------------------------------------------------------------
    /**
     * AMD FG å¼€å…³æŽ¨é€ï¼ˆDx12Config.amd_fgï¼Œé»˜è®¤ 0ï¼‰ã€‚
     *
     * <p>å¿…é¡»åœ¨ surface åˆ›å»ºä¹‹å‰æŽ¨é€ï¼šåŽŸç”Ÿä¾§åœ¨ surface é…ç½®é˜¶æ®µå†³å®šæ˜¯å¦æŠŠ
     * swapchain æ¢æˆ FFX FrameInterpolationSwapchainã€‚amd_fg=0 æ—¶åŽŸç”Ÿä¾§ä¸åŠ è½½
     * FG DLLã€ä¸å»º contextã€å‘ˆçŽ°è·¯å¾„ä¸ŽæœªæŽ¥å…¥è¯¥ç‰¹æ€§æ—¶å®Œå…¨ä¸€è‡´ã€‚
     */
    public static native void dx12SetAmdFgConfig(boolean enabled);

    /**
     * 运动闸门阈值（像素，0 = 关闭）：逐帧相机位移 >= 该值时不生成插值帧。
     * 由 Dx12Backend.pushAmdFgConfig() 推送；环境变量 DX12_FG_INTERP_GATE_PX 覆盖。
     */
    public static native void dx12SetAmdFgInterpGatePx(int px);

    /** FG æ˜¯å¦å·²å®Œæ•´å°±ç»ªï¼ˆswapchain å·²æŽ¥ç®¡ + context å·²å»º + æœ¬å¸§å·²å–‚è¾“å…¥ï¼‰ã€‚ */
    public static native boolean dx12AmdFgIsActive();

    /** åœºæ™¯åˆ‡æ¢/ä¼ é€ç­‰å¯¼è‡´æ—¶é—´åŽ†å²å¤±æ•ˆæ—¶è°ƒç”¨ï¼šä¸‹ä¸€å¸§å¸¦ reset äº¤ç»™ FGã€‚ */
    public static native void dx12AmdFgReset();

    /** ä¸€è¡Œ AMD FG çŠ¶æ€æ–‡æ¡ˆï¼ˆæ¸²æŸ“å¸§/æ’å€¼å¸§è®¡æ•°ã€frameIDï¼‰ã€‚ */
    public static native String dx12GetAmdFgStatus();

    /** è¿”å›žå½“å‰ acquire çš„ back buffer åŽŸå§‹èµ„æºæŒ‡é’ˆï¼Œç”¨äºŽ blit/readbackï¼ˆä¸ä¾èµ–ç¼“å­˜ï¼‰ã€‚ */
    public static native long dx12GetBackBufferHandle(long surface);

    /**
     * è¿”å›žå½“å‰ command context æ¸²æŸ“ pass ä¸­ç¬¬ä¸€ä¸ªæ´»è·ƒé¢œè‰²é™„ä»¶çš„çº¹ç†å¥æŸ„ã€‚
     * è‹¥åœ¨ pass å¤–æˆ–æ— é¢œè‰²é™„ä»¶åˆ™è¿”å›ž 0ã€‚ç”¨äºŽæ›¿ä»£ç¼“å­˜çš„ lastColorTextureHandleã€‚
     */
    public static native long dx12GetActiveColorTexture(long ctx);

    /** Whether the last present reported a suboptimal status. */
    public static native boolean dx12IsSurfaceSuboptimal(long surface);

    /** P6 è¯Šæ–­ï¼šè¯»å›žå½“å‰ back buffer 3x3 é‡‡æ ·åƒç´ ï¼Œè¿”å›ž int[36]ï¼ˆ9åƒç´ Ã—RGBAï¼‰ã€‚ä¸º null è¡¨ç¤ºå¤±è´¥ã€‚ */
    public static native int[] dx12ReadbackSurfacePixels(long surface);

    /** P6 è¯Šæ–­ï¼šè¯»å›žä»»æ„çº¹ç† 3x3 é‡‡æ ·åƒç´ ï¼Œè¿”å›ž int[36]ï¼ˆ9åƒç´ Ã—RGBAï¼‰ã€‚ä¸º null è¡¨ç¤ºå¤±è´¥ã€‚ */
    public static native int[] dx12ReadbackTexturePixels(long texHandle);

    /** P27 è¯Šæ–­ï¼šæŠŠæŒ‡å®šçº¹ç†å®Œæ•´ dump ä¸º dx12_dump_<tag>.bmpï¼ˆå·¥ä½œç›®å½•ï¼‰+ æ—¥å¿— ASCII ç¼©ç•¥å›¾ã€‚ */
    public static native void dx12DumpTextureToFile(long texHandle, String tag);

    /** Destroy a surface created by {@link #dx12CreateSurface}. */
    public static native void dx12DestroySurface(long surface);

    /** P6 è¯Šæ–­ï¼šè¿”å›žå½“å‰ active surface çš„ native handleï¼ˆç”¨äºŽ readback æ¸¸æˆå®žé™…æ¸²æŸ“ç”»é¢ï¼‰ã€‚ */
    public static native long dx12GetActiveSurfaceHandle();

    /** æžšä¸¾æ‰€æœ‰ D3D12 æ”¯æŒçš„é€‚é…å™¨ï¼Œè¿”å›ž JSON æ•°ç»„å­—ç¬¦ä¸²ã€‚ */
    public static native String dx12EnumerateAdapters();

    /** è¿”å›žå½“å‰å·²åˆ›å»ºè®¾å¤‡çš„å…¨å±€å‘½ä»¤é˜Ÿåˆ— COM æŒ‡é’ˆï¼ˆlongï¼‰ã€‚0 è¡¨ç¤ºæœªåˆå§‹åŒ–ã€‚ */
    public static native long dx12GetQueueHandle();

    /** è¿”å›žå½“å‰å·²åˆ›å»ºè®¾å¤‡çš„å…¨å±€è®¾å¤‡ COM æŒ‡é’ˆï¼ˆlongï¼‰ã€‚0 è¡¨ç¤ºæœªåˆå§‹åŒ–ã€‚ */
    public static native long dx12GetDeviceHandle();

    /** åˆ›å»ºä¸€ä¸ªéšè—çš„ Win32 çª—å£ï¼Œè¿”å›ž HWNDï¼ˆç”¨äºŽæµ‹è¯•æ¸²æŸ“å¾ªçŽ¯ï¼‰ã€‚0 è¡¨ç¤ºå¤±è´¥ã€‚ */
    public static native long dx12CreateHiddenWindow(int width, int height);

    /** é”€æ¯éšè—çª—å£ã€‚ */
    public static native void dx12DestroyHiddenWindow(long hwnd);

    // -----------------------------------------------------------------------
    // P6: render pass å†… draw å‘½ä»¤å½•åˆ¶
    // -----------------------------------------------------------------------

    /**
     * Bind a graphics pipeline (PSO). {@code hasDepth} selects the with-depth
     * or without-depth PSO variant (mirror of the Vulkan withDepth/withoutDepth
     * pipeline pair).
     *
     * @return true on success
     */
    public static native boolean dx12SetPipeline(long ctx, long pipeline, boolean hasDepth);

    /** Set the scissor rect (x, y, width, height) on the open render pass. */
    public static native boolean dx12SetScissor(long ctx, int x, int y, int width, int height);

    /**
     * Bind a vertex buffer to {@code slot} (0..15). {@code stride} is the
     * per-vertex byte size from the pipeline's vertex format binding.
     */
    public static native boolean dx12SetVertexBuffer(long ctx, int slot, long buffer,
        long offset, int stride);

    /** Bind an index buffer; {@code indexType} 0=SHORT(R16_UINT), 1=INT(R32_UINT). */
    public static native boolean dx12SetIndexBuffer(long ctx, long buffer, int indexType);

    /**
     * Push the draw's descriptors into the transient per-frame heap and bind
     * root descriptor table 0 (mirror of the Vulkan push descriptors).
     * Parallel arrays, one entry per pipeline binding in declaration order:
     * types 0=CBV / 1=SRV(texture view) / 2=SRV(texel buffer); for CBV the
     * matching buffer/offset/length; for texel buffers buffer/texelFormat;
     * for texture views the Dx12GpuTextureView handle.
     *
     * <p>{@code count} is the number of valid leading entries. The caller may pass arrays that
     * are longer than the binding list (they are reused scratch buffers to avoid allocating six
     * arrays per draw), so the native side must never infer the binding count from the array
     * length.
     *
     * @return true on success
     */
    public static native boolean dx12PushDescriptors(long ctx, int count, int[] types,
        long[] buffers, long[] offsets, long[] lengths, int[] texelFormats, long[] views);

    /** DrawIndexedInstanced on the open render pass. */
    public static native boolean dx12DrawIndexed(long ctx, int indexCount,
        int instanceCount, int firstIndex, int baseVertex, int firstInstance);

    /** DrawInstanced on the open render pass. */
    public static native boolean dx12Draw(long ctx, int vertexCount, int instanceCount,
        int firstVertex, int firstInstance);

    /** ExecuteIndirect (DrawIndexedInstanced) with the given command buffer. */
    public static native boolean dx12DrawIndexedIndirect(long ctx, long commands,
        long offset, int drawCount);

    /**
     * ABI v2: record {@code count} {@code DrawIndexedInstanced} calls in one native call,
     * optionally setting one root CBV before every record.
     *
     * <p>{@code cbvIndex == -1} records plain draws (the 26.4 interleaved
     * {@code multiDrawIndexed} path); otherwise every record sets root parameter
     * {@code cbvIndex} to {@code cbvBuffers[i] + cbvOffsets[i]} first (the terrain
     * {@code ChunkSection} path). The caller must have pushed the non-varying descriptors and
     * bound the PSO/vertex/index state before the call; this export changes none of them.
     *
     * <p>Arrays are validated in the bridge (short/negative input is a typed {@code false}, never
     * a Rust panic). {@code cbvBuffers}/{@code cbvOffsets} may be null/empty when
     * {@code cbvIndex == -1}.
     */
    public static native boolean dx12DrawIndexedBatch(long ctx, int count, int cbvIndex,
        long[] cbvBuffers, long[] cbvOffsets, int[] indexCounts, int[] firstIndices,
        int[] baseVertices, int instanceCount, int firstInstance);

    /** ExecuteIndirect (DrawInstanced) with the given command buffer. */
    public static native boolean dx12DrawIndirect(long ctx, long commands,
        long offset, int drawCount);

    // -----------------------------------------------------------------------
    // ABI negotiation
    // -----------------------------------------------------------------------
    private static volatile int ABI_LEVEL = 1;

    /** Set once from the {@code dx12CreateDevice} probe string (never from a symbol probe). */
    public static void setAbiLevel(int level) {
        ABI_LEVEL = Math.max(1, level);
    }

    /**
     * Parse the {@code abi=N} token carried by the {@code dx12CreateDevice} probe string.
     * Returns 1 when the token is absent or malformed, which is the frozen C++ oracle's case
     * and the safe serial path. Package-private so the negotiation is unit-tested without a
     * device.
     */
    static int parseAbiLevel(String probe) {
        if (probe == null) {
            return 1;
        }
        int at = probe.indexOf("abi=");
        if (at < 0) {
            return 1;
        }
        int i = at + 4;
        int level = 0;
        boolean digits = false;
        while (i < probe.length() && Character.isDigit(probe.charAt(i))) {
            digits = true;
            level = level * 10 + (probe.charAt(i) - '0');
            i++;
        }
        return digits && level >= 1 ? level : 1;
    }

    /** True when the loaded DLL exports the additive ABI v2 batch entry. */
    public static boolean hasAbiV2() {
        return ABI_LEVEL >= 2;
    }

    public static int abiLevel() {
        return ABI_LEVEL;
    }

    private Dx12Native() {
    }
}
