package com.xgdt.dx12.dx12;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import com.mojang.renderpearl.api.GpuFormat;
import com.mojang.renderpearl.api.commands.RenderPass;
import com.mojang.renderpearl.api.commands.RenderPassDescriptor;
import com.mojang.renderpearl.api.pipeline.IndexType;
import com.mojang.renderpearl.api.pipeline.RenderPassLayout;
import com.mojang.renderpearl.api.textures.GpuTexture;
import com.mojang.renderpearl.api.textures.GpuTextureView;
import java.lang.reflect.Proxy;
import java.util.Arrays;
import java.util.List;
import net.minecraft.client.renderer.RenderPassLayouts;
import org.joml.Vector4f;
import org.jspecify.annotations.Nullable;
import org.junit.jupiter.api.Test;

/**
 * CPU tests for the 26.4 render-pass policy. The class under test is deliberately free of native
 * calls, so the subpass mapping, the clear-on-first-use rule and the explicit refusals can be
 * verified without a D3D12 device (the client/GPU lane is not available to this change).
 */
final class Dx12RenderPassPlanTest {

    @Test
    void twoSubpassLayoutMapsEachSubpassToItsOwnColourAndKeepsDepth() {
        var builder = RenderPassLayout.builder("two subpasses");
        var colour0 = builder.withAttachment(GpuFormat.RGBA8_UNORM);
        var depth = builder.withAttachment(GpuFormat.D32_FLOAT);
        var colour1 = builder.withAttachment(GpuFormat.RGBA16_FLOAT);
        var first = builder.withSubpass("first");
        first.withColorAttachment(colour0).withDepthAttachment(depth);
        var second = builder.withSubpass("second");
        second.withColorAttachment(colour1).withDepthAttachment(depth);
        RenderPassLayout layout = builder.build();

        RenderPassDescriptor.Attachment clearRed = attachment(GpuFormat.RGBA8_UNORM, true, true,
            new RenderPassDescriptor.Attachment.ClearValue(new Vector4f(1, 0, 0, 1), 0, (byte) 0));
        RenderPassDescriptor.Attachment depthAttachment = attachment(GpuFormat.D32_FLOAT, true,
            true, new RenderPassDescriptor.Attachment.ClearValue(new Vector4f(), 1.0f, (byte) 0));
        RenderPassDescriptor.Attachment clearGreen = attachment(GpuFormat.RGBA16_FLOAT, true,
            true, new RenderPassDescriptor.Attachment.ClearValue(new Vector4f(0, 1, 0, 1), 0,
                (byte) 0));
        Dx12RenderPassPlan plan = plan(layout, List.of(clearRed, depthAttachment, clearGreen));

        assertEquals(2, plan.subpassCount());
        assertEquals(List.of(0), plan.colorAttachments(0));
        assertEquals(List.of(2), plan.colorAttachments(1));
        assertEquals(1, plan.depthAttachment(0));
        assertEquals(1, plan.depthAttachment(1));
        assertEquals(List.of(), plan.inputAttachments(0));
        assertEquals(List.of(), plan.inputAttachments(1));
        assertFalse(plan.hasInputAttachments());
        assertFalse(plan.hasFeedbackLoop());
        assertFalse(plan.hasUnusedColorSlot());
    }

    @Test
    void clearIsAppliedAtTheAttachmentsFirstFramebufferUseOnly() {
        var builder = RenderPassLayout.builder("clear once");
        var colour0 = builder.withAttachment(GpuFormat.RGBA8_UNORM);
        var depth = builder.withAttachment(GpuFormat.D32_FLOAT);
        var colour1 = builder.withAttachment(GpuFormat.RGBA16_FLOAT);
        var first = builder.withSubpass("first");
        first.withColorAttachment(colour0).withDepthAttachment(depth);
        var second = builder.withSubpass("second");
        second.withColorAttachment(colour1).withDepthAttachment(depth);
        RenderPassLayout layout = builder.build();

        Dx12RenderPassPlan plan = plan(layout, List.of(
            attachment(GpuFormat.RGBA8_UNORM, true, true, colourClear()),
            attachment(GpuFormat.D32_FLOAT, true, true, depthClear(1.0f)),
            attachment(GpuFormat.RGBA16_FLOAT, true, false, colourClear())));

        // Subpass 0 clears its colour and depth at first use.
        assertTrue(plan.shouldClear(0, 0));
        assertTrue(plan.shouldClear(0, 1));
        // Subpass 1 binds the same depth: the pass must NOT clear it again (it would erase the
        // depth the first subpass just wrote).
        assertFalse(plan.shouldClear(1, 1));
        // Colour1 is first used in subpass 1, so its clear is deferred to that begin.
        assertFalse(plan.shouldClear(0, 2));
        assertTrue(plan.shouldClear(1, 2));
        assertEquals(0, plan.firstFramebufferUse(0));
        assertEquals(0, plan.firstFramebufferUse(1));
        assertEquals(1, plan.firstFramebufferUse(2));
    }

    @Test
    void theActual264OitLayoutHasFiveSubpassesAndClearsEachTargetOnce() {
        RenderPassLayout layout = RenderPassLayouts.OIT;
        List<RenderPassDescriptor.Attachment> attachments = List.of(
            attachment(GpuFormat.RGBA8_UNORM, true, true, null),
            attachment(GpuFormat.D32_FLOAT, true, true, null),
            attachment(GpuFormat.RGBA32_FLOAT, true, false, colourClear()),
            attachment(GpuFormat.RGBA32_FLOAT, false, false, null),
            attachment(GpuFormat.RGBA16_FLOAT, true, false, colourClear()),
            attachment(GpuFormat.RGBA16_FLOAT, true, false, colourClear()),
            attachment(GpuFormat.RGBA16_FLOAT, true, false, colourClear()));
        Dx12RenderPassPlan plan = plan(layout, attachments);

        assertEquals(5, plan.subpassCount());
        assertEquals(List.of(2), plan.colorAttachments(0));
        assertEquals(List.of(3), plan.colorAttachments(1));
        assertEquals(List.of(4, 5), plan.colorAttachments(2));
        assertEquals(List.of(6), plan.colorAttachments(3));
        assertEquals(List.of(0), plan.colorAttachments(4));
        for (int subpass = 0; subpass < 5; ++subpass) {
            assertEquals(1, plan.depthAttachment(subpass));
        }
        assertEquals(List.of(2), plan.inputAttachments(1));
        assertEquals(List.of(3), plan.inputAttachments(2));
        assertEquals(Arrays.asList(3, -1, 4, 5), plan.inputAttachments(3));
        assertEquals(Arrays.asList(3, 6, 4, 5), plan.inputAttachments(4));
        assertTrue(plan.hasInputAttachments(), "OIT is the 26.4 input-attachment layout");
        assertFalse(plan.hasFeedbackLoop());
        assertFalse(plan.hasUnusedColorSlot());

        assertEquals(0, plan.firstFramebufferUse(2));
        assertEquals(1, plan.firstFramebufferUse(3));
        assertEquals(2, plan.firstFramebufferUse(4));
        assertEquals(2, plan.firstFramebufferUse(5));
        assertEquals(3, plan.firstFramebufferUse(6));
        assertEquals(4, plan.firstFramebufferUse(0));
        assertEquals(0, plan.firstFramebufferUse(1));

        assertTrue(plan.shouldClear(0, 2), "depth bounds colour");
        assertFalse(plan.shouldClear(1, 2));
        assertFalse(plan.hasClearValue(3), "DepthBoundsCulled is dont-load-dont-store");
        assertTrue(plan.shouldClear(2, 4));
        assertTrue(plan.shouldClear(2, 5));
        assertFalse(plan.shouldClear(3, 4), "transmittance targets are not re-cleared");
        assertTrue(plan.shouldClear(3, 6), "accumulate target");
        assertFalse(plan.shouldClear(4, 0), "composite writes the main colour, no clear");

        // load/store flags are read, not merely ignored: the emulation preserves both because a
        // D3D12 target cannot be discarded across the end/begin pair (see Dx12RenderPassPlan).
        assertTrue(plan.loads(0));
        assertTrue(plan.stores(0));
        assertTrue(plan.loads(2));
        assertFalse(plan.stores(2), "dont-store is a tiling hint");
        assertFalse(plan.loads(3), "dont-load-dont-store stage target");
        assertFalse(plan.stores(3));
        assertEquals(1, plan.dontLoadCount());
        assertEquals(5, plan.dontStoreCount());
    }

    @Test
    void advancingWalksExactlyTheLayoutsSubpasses() {
        RenderPassLayout layout = RenderPassLayouts.OIT;
        Dx12RenderPassPlan plan = plan(layout, oitAttachments());

        assertEquals(0, plan.currentSubpassIndex());
        for (int expected = 1; expected < 5; ++expected) {
            assertTrue(plan.advance());
            assertEquals(expected, plan.currentSubpassIndex());
        }
        assertTrue(plan.isLastSubpass());
        assertFalse(plan.advance(), "a sixth nextSubpass() must not move past Composite");
        assertEquals(4, plan.currentSubpassIndex());
    }

    @Test
    void the264LayoutBuilderRejectsASameSubpassReadWritePair() {
        var builder = RenderPassLayout.builder("feedback");
        var colour = builder.withAttachment(GpuFormat.RGBA8_UNORM);
        var subpass = builder.withSubpass("read and write");
        // The frontend layout builder already forbids this, so a feedback loop cannot be
        // constructed through the public API; Dx12RenderPassPlan keeps the defense-in-depth check
        // for a descriptor that is built another way.
        subpass.withInputAttachment(colour);
        assertThrows(IllegalStateException.class,
            () -> subpass.withColorAttachment(colour));
    }

    @Test
    void anUnusedColourSlotIsFlagged() {
        var builder = RenderPassLayout.builder("hole");
        var colour0 = builder.withAttachment(GpuFormat.RGBA8_UNORM);
        var colour2 = builder.withAttachment(GpuFormat.RGBA8_UNORM);
        var subpass = builder.withSubpass("hole");
        subpass.withColorAttachment(colour0)
            .withColorAttachment(null, 1)
            .withColorAttachment(colour2, 2);
        Dx12RenderPassPlan plan = plan(builder.build(), List.of(
            attachment(GpuFormat.RGBA8_UNORM, true, true, null),
            attachment(GpuFormat.RGBA8_UNORM, true, true, null)));
        assertTrue(plan.hasUnusedColorSlot());
        assertTrue(Dx12CommandEncoderBackend.refusalReason(plan).contains("unused colour slot"));
    }

    @Test
    void theEncoderRefusalGateOnlyRejectsTheUnsupportedShapes() {
        var builder = RenderPassLayout.builder("supported two subpasses");
        var colour0 = builder.withAttachment(GpuFormat.RGBA8_UNORM);
        var depth = builder.withAttachment(GpuFormat.D32_FLOAT);
        var colour1 = builder.withAttachment(GpuFormat.RGBA16_FLOAT);
        builder.withSubpass("first").withColorAttachment(colour0).withDepthAttachment(depth);
        builder.withSubpass("second").withColorAttachment(colour1).withDepthAttachment(depth);
        Dx12RenderPassPlan supported = plan(builder.build(), List.of(
            attachment(GpuFormat.RGBA8_UNORM, true, true, null),
            attachment(GpuFormat.D32_FLOAT, true, true, null),
            attachment(GpuFormat.RGBA16_FLOAT, true, true, null)));
        assertNull(Dx12CommandEncoderBackend.refusalReason(supported),
            "a normal two-subpass layout without input attachments is emulated, not refused");

        Dx12RenderPassPlan oit = plan(RenderPassLayouts.OIT, oitAttachments());
        assertTrue(Dx12CommandEncoderBackend.refusalReason(oit).contains("input attachments"));
    }

    @Test
    void attachmentCountAndRenderAreaMismatchesAreRejected() {
        var builder = RenderPassLayout.builder("one");
        var colour = builder.withAttachment(GpuFormat.RGBA8_UNORM);
        builder.withSubpass("one").withColorAttachment(colour);
        RenderPassLayout layout = builder.build();

        assertThrows(IllegalArgumentException.class,
            () -> Dx12RenderPassPlan.create(new RenderPassDescriptor(() -> "one", layout,
                List.of(), new RenderPass.RenderArea(0, 0, 64, 64))));
        assertThrows(IllegalArgumentException.class,
            () -> Dx12RenderPassPlan.create(new RenderPassDescriptor(() -> "one", layout,
                List.of(attachment(GpuFormat.RGBA8_UNORM, true, true, null)),
                new RenderPass.RenderArea(1, 1, 320, 240))));
    }

    @Test
    void aRefusedLayoutDropsEveryBindingDrawAndNativeSubpassTransition() {
        Dx12RenderPassPlan plan = plan(RenderPassLayouts.OIT, oitAttachments());
        long requestsBefore = Dx12RenderPassBackend.gViewportRequests;
        long refusalsBefore = Dx12RenderPassBackend.gViewportRefusals;
        Dx12RenderPassBackend backend = new Dx12RenderPassBackend(null, 0L, null, plan,
            new RenderPass.RenderArea(0, 0, 320, 240), 320, 240, true, 0L, false, true);

        // Full-attachment viewport is already the default; a sub-rectangle is counted and refused.
        backend.setViewport(0, 0, 320, 240);
        backend.setViewport(10, 10, 32, 32);
        assertEquals(requestsBefore + 2, Dx12RenderPassBackend.gViewportRequests);
        assertEquals(refusalsBefore + 1, Dx12RenderPassBackend.gViewportRefusals);

        // The refusal path never calls the native encoder (ctx=0L here would otherwise crash), so
        // this also proves the pass cannot record into subpass-0 attachments.
        backend.nextSubpass();
        assertEquals(1, plan.currentSubpassIndex());
        for (int i = 2; i < 5; ++i) {
            backend.nextSubpass();
            assertEquals(i, plan.currentSubpassIndex());
        }
        backend.nextSubpass();
        assertEquals(4, plan.currentSubpassIndex(), "must not advance past Composite");

        backend.drawIndexed(3, 1, 0, 0, 0);
        backend.draw(3, 1, 0, 0);
        backend.drawIndexedIndirect(null, 1);
        backend.drawIndirect(null, 1);
        backend.setVertexBuffer(0, null);
        backend.setIndexBuffer(null, IndexType.INT);
        backend.setUniform(0, new Object());
        backend.pushConstants(java.nio.ByteBuffer.allocate(0));
        backend.enableScissor(0, 0, 16, 16);
        backend.disableScissor();
    }

    private static Dx12RenderPassPlan plan(RenderPassLayout layout,
        List<RenderPassDescriptor.Attachment> attachments) {
        return Dx12RenderPassPlan.create(new RenderPassDescriptor(() -> layout.name(), layout,
            attachments, new RenderPass.RenderArea(0, 0, 320, 240)));
    }

    private static List<RenderPassDescriptor.Attachment> oitAttachments() {
        return List.of(
            attachment(GpuFormat.RGBA8_UNORM, true, true, null),
            attachment(GpuFormat.D32_FLOAT, true, true, null),
            attachment(GpuFormat.RGBA32_FLOAT, true, false, colourClear()),
            attachment(GpuFormat.RGBA32_FLOAT, false, false, null),
            attachment(GpuFormat.RGBA16_FLOAT, true, false, colourClear()),
            attachment(GpuFormat.RGBA16_FLOAT, true, false, colourClear()),
            attachment(GpuFormat.RGBA16_FLOAT, true, false, colourClear()));
    }

    private static RenderPassDescriptor.Attachment attachment(GpuFormat format, boolean load,
        boolean store, RenderPassDescriptor.Attachment.@Nullable ClearValue clear) {
        GpuTexture texture = texture(format);
        GpuTextureView view = view(texture);
        return new RenderPassDescriptor.Attachment(view, load, store, clear);
    }

    private static RenderPassDescriptor.Attachment.ClearValue colourClear() {
        return new RenderPassDescriptor.Attachment.ClearValue(new Vector4f(0, 0, 0, 0), 0, (byte) 0);
    }

    private static RenderPassDescriptor.Attachment.ClearValue depthClear(float value) {
        return new RenderPassDescriptor.Attachment.ClearValue(new Vector4f(), value, (byte) 0);
    }

    private static GpuTexture texture(GpuFormat format) {
        return (GpuTexture) Proxy.newProxyInstance(Dx12RenderPassPlanTest.class.getClassLoader(),
            new Class<?>[]{GpuTexture.class}, (proxy, method, args) -> switch (method.getName()) {
                case "getWidth", "getHeight" -> 320;
                case "getDepthOrLayers", "getMipLevels" -> 1;
                case "getFormat" -> format;
                case "usage" -> GpuTexture.USAGE_RENDER_ATTACHMENT
                    | GpuTexture.USAGE_TEXTURE_BINDING | GpuTexture.USAGE_COPY_DST;
                case "getLabel" -> "plan-test";
                case "isClosed" -> false;
                case "close" -> null;
                case "hashCode" -> System.identityHashCode(proxy);
                case "equals" -> proxy == args[0];
                case "toString" -> "plan-test-texture";
                default -> throw new UnsupportedOperationException(method.getName());
            });
    }

    private static GpuTextureView view(GpuTexture texture) {
        return (GpuTextureView) Proxy.newProxyInstance(
            Dx12RenderPassPlanTest.class.getClassLoader(),
            new Class<?>[]{GpuTextureView.class}, (proxy, method, args) -> switch (method.getName()) {
                case "texture" -> texture;
                case "baseMipLevel" -> 0;
                case "mipLevels" -> 1;
                case "getWidth" -> 320;
                case "getHeight" -> 240;
                case "isClosed" -> false;
                case "close" -> null;
                case "hashCode" -> System.identityHashCode(proxy);
                case "equals" -> proxy == args[0];
                case "toString" -> "plan-test-view";
                default -> throw new UnsupportedOperationException(method.getName());
            });
    }
}
