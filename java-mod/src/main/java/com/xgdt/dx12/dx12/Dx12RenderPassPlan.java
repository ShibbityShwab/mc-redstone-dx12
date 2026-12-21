package com.xgdt.dx12.dx12;

import com.mojang.renderpearl.api.commands.RenderPass;
import com.mojang.renderpearl.api.commands.RenderPassDescriptor;
import com.mojang.renderpearl.api.pipeline.RenderPassLayout;
import com.mojang.renderpearl.api.textures.GpuTextureView;
import java.util.ArrayList;
import java.util.List;
import java.util.function.Supplier;
import net.fabricmc.api.EnvType;
import net.fabricmc.api.Environment;
import org.jspecify.annotations.Nullable;

/**
 * Pure-Java execution plan for one 26.4 {@link RenderPassDescriptor}.
 *
 * <p>Direct3D 12 has no subpasses, so the adapter emulates them: the native pass is ended and
 * re-begun for the next subpass with exactly that subpass's colour/depth attachments. The
 * attachment contents survive an end/begin pair (D3D12 render targets are ordinary resources),
 * and {@code dx12EndRenderPass}/{@code dx12BeginRenderPass} insert the COMMON↔RENDER_TARGET
 * barriers on both sides, which is the subpass dependency the Vulkan backend gets from
 * {@code vkCmdNextSubpass}. This class owns the policy that must match the 26.4 descriptor:
 *
 * <ul>
 *   <li>which flat attachment index is colour/depth for each subpass (including
 *       {@link RenderPassLayout#ATTACHMENT_UNUSED});</li>
 *   <li><b>clear-on-first-framebuffer-use</b>: an attachment's {@code clearValue} is applied once,
 *       at the first subpass that binds it as colour or depth. Re-applying it at every subpass
 *       would wipe data written by an earlier subpass, which is exactly the OIT
 *       depth-bounds→cull→transmittance chain;</li>
 *   <li>the shapes this backend cannot emulate (input attachments, same-subpass feedback, an
 *       unused colour slot before a used one) so the encoder can refuse them explicitly instead of
 *       drawing into the wrong attachment.</li>
 * </ul>
 *
 * <p><b>load/store:</b> D3D12's ordinary PSO path always preserves render-target contents.
 * {@code load=false} therefore behaves as load (contents are stale but the Vulkan contract says
 * they are undefined, and the client writes every pixel it later reads); {@code store=false}
 * behaves as store. The store behaviour is mandatory for correctness here because the next
 * emulated subpass is a new D3D12 pass and a discarded attachment cannot be read back as an input
 * attachment. Both are performance hints in 26.4; neither is observable in the rendered image.
 *
 * <p>The class is deliberately free of native calls so the policy can be unit-tested on the CPU
 * (see {@code Dx12RenderPassPlanTest}).
 */
@Environment(EnvType.CLIENT)
final class Dx12RenderPassPlan {
    /**
     * 26.4 descriptor label supplier (for example "Main"/"Solid" for the world main pass, "Sky").
     * Kept lazy: it is evaluated only by the opt-in timing path, so the default-off path does
     * not call it at all.
     */
    private final @Nullable Supplier<String> labelSupplier;
    private final RenderPassLayout layout;
    private final List<RenderPassDescriptor.Attachment> attachments;
    private final RenderPass.@Nullable RenderArea renderArea;
    private final int width;
    private final int height;
    /** First subpass that binds attachment i as colour or depth; -1 when it is never bound. */
    private final int[] firstFramebufferUse;
    /** First subpass whose begin must clear attachment i; -1 when there is no clear value. */
    private final int[] firstClearSubpass;
    private final boolean[] attachmentLoad;
    private final boolean[] attachmentStore;
    private final boolean hasInputAttachments;
    private final boolean hasFeedbackLoop;
    private final boolean hasUnusedColorSlot;
    private final boolean allSubpassesRenderable;
    private int currentSubpass;

    private Dx12RenderPassPlan(@Nullable Supplier<String> labelSupplier, RenderPassLayout layout,
        List<RenderPassDescriptor.Attachment> attachments,
        RenderPass.@Nullable RenderArea renderArea) {
        this.labelSupplier = labelSupplier;
        this.layout = layout;
        this.attachments = attachments;
        this.renderArea = renderArea;

        int attachmentCount = layout.attachmentFormats().size();
        if (attachments.size() != attachmentCount) {
            throw new IllegalArgumentException("render pass '" + layout.name() + "' has "
                + attachments.size() + " attachment view(s) but the layout declares "
                + attachmentCount);
        }
        if (attachmentCount > RenderPassLayout.MAXIMUM_ATTACHMENTS) {
            throw new IllegalArgumentException("render pass '" + layout.name() + "' has "
                + attachmentCount + " attachments (max " + RenderPassLayout.MAXIMUM_ATTACHMENTS + ")");
        }
        int subpassCount = layout.subpasses().size();
        if (subpassCount < 1 || subpassCount > RenderPassLayout.MAXIMUM_SUBPASSES) {
            throw new IllegalArgumentException("render pass '" + layout.name() + "' has "
                + subpassCount + " subpass(es) (expected 1.." + RenderPassLayout.MAXIMUM_SUBPASSES
                + ")");
        }

        this.firstFramebufferUse = new int[attachmentCount];
        this.firstClearSubpass = new int[attachmentCount];
        this.attachmentLoad = new boolean[attachmentCount];
        this.attachmentStore = new boolean[attachmentCount];
        java.util.Arrays.fill(this.firstFramebufferUse, -1);
        java.util.Arrays.fill(this.firstClearSubpass, -1);

        int resolvedWidth = 0;
        int resolvedHeight = 0;
        for (int i = 0; i < attachmentCount; ++i) {
            RenderPassDescriptor.Attachment attachment = attachments.get(i);
            if (attachment == null || attachment.textureView() == null) {
                throw new IllegalArgumentException("render pass '" + layout.name()
                    + "' attachment " + i + " has no texture view");
            }
            this.attachmentLoad[i] = attachment.load();
            this.attachmentStore[i] = attachment.store();
            GpuTextureView view = attachment.textureView();
            int attachmentWidth = view.getWidth(0);
            int attachmentHeight = view.getHeight(0);
            if (attachmentWidth <= 0 || attachmentHeight <= 0) {
                throw new IllegalArgumentException("render pass '" + layout.name()
                    + "' attachment " + i + " has an empty view ("
                    + attachmentWidth + "x" + attachmentHeight + ")");
            }
            if (resolvedWidth == 0) {
                resolvedWidth = attachmentWidth;
                resolvedHeight = attachmentHeight;
            } else if (attachmentWidth != resolvedWidth || attachmentHeight != resolvedHeight) {
                throw new IllegalArgumentException("render pass '" + layout.name()
                    + "' attachment " + i + " is " + attachmentWidth + "x" + attachmentHeight
                    + " but attachment 0 is " + resolvedWidth + "x" + resolvedHeight
                    + " (26.4 requires every attachment view to be the same size)");
            }
        }

        boolean inputAttachments = false;
        boolean feedbackLoop = false;
        boolean unusedColorSlot = false;
        boolean allRenderable = true;
        for (int s = 0; s < subpassCount; ++s) {
            RenderPassLayout.Subpass subpass = layout.subpass(s);
            var colors = subpass.colorAttachments();
            var inputs = subpass.inputAttachments();
            boolean subpassHasTarget = false;
            if (colors.size() > RenderPassLayout.MAX_COLOR_ATTACHMENTS) {
                throw new IllegalArgumentException("render pass '" + layout.name() + "' subpass '"
                    + subpass.name() + "' has " + colors.size() + " colour attachments (max "
                    + RenderPassLayout.MAX_COLOR_ATTACHMENTS + ")");
            }
            if (inputs.size() > RenderPassLayout.MAX_INPUT_ATTACHMENTS) {
                throw new IllegalArgumentException("render pass '" + layout.name() + "' subpass '"
                    + subpass.name() + "' has " + inputs.size() + " input attachments (max "
                    + RenderPassLayout.MAX_INPUT_ATTACHMENTS + ")");
            }

            for (int i = 0; i < colors.size(); ++i) {
                int index = colors.getByte(i);
                checkIndex(index, attachmentCount, layout, subpass, "colour");
                if (index == RenderPassLayout.ATTACHMENT_UNUSED) {
                    // dx12BeginRenderPass currently skips zero handles, which compacts the RTV
                    // array. A PSO whose NumRenderTargets was compiled for the full slot count
                    // would then bind the wrong targets (an unused slot in the middle shifts every
                    // later RTV down one). The client does not produce this shape; refuse it rather
                    // than risk binding a subpass's colour to the wrong texture.
                    unusedColorSlot = true;
                    continue;
                }
                subpassHasTarget = true;
                if (this.firstFramebufferUse[index] < 0) {
                    this.firstFramebufferUse[index] = s;
                }
            }

            int depth = subpass.depthStencilAttachment();
            checkIndex(depth, attachmentCount, layout, subpass, "depth/stencil");
            if (depth != RenderPassLayout.ATTACHMENT_UNUSED) {
                subpassHasTarget = true;
                if (this.firstFramebufferUse[depth] < 0) {
                    this.firstFramebufferUse[depth] = s;
                }
            }

            for (int i = 0; i < inputs.size(); ++i) {
                int input = inputs.getByte(i);
                checkIndex(input, attachmentCount, layout, subpass, "input");
                if (input == RenderPassLayout.ATTACHMENT_UNUSED) {
                    continue;
                }
                inputAttachments = true;
                if (input == depth || contains(colors, input)) {
                    // A resource cannot be an input attachment and a render target of the same
                    // subpass in D3D12; Vulkan forbids it too. Refuse the shape explicitly.
                    feedbackLoop = true;
                }
            }
            // A subpass with no colour and no depth has no native attachment set to begin; the
            // emulation would either bind the previous subpass's targets or record nothing. No
            // 26.4 layout has this shape, so it is refused rather than guessed.
            allRenderable &= subpassHasTarget;
        }

        for (int i = 0; i < attachmentCount; ++i) {
            if (this.firstFramebufferUse[i] >= 0 && attachments.get(i).clearValue() != null) {
                this.firstClearSubpass[i] = this.firstFramebufferUse[i];
            }
        }

        if (renderArea != null) {
            if (renderArea.x() < 0 || renderArea.y() < 0 || renderArea.width() <= 0
                || renderArea.height() <= 0
                || (long) renderArea.x() + renderArea.width() > resolvedWidth
                || (long) renderArea.y() + renderArea.height() > resolvedHeight) {
                throw new IllegalArgumentException("render pass '" + layout.name()
                    + "' render area " + renderArea + " is outside the "
                    + resolvedWidth + "x" + resolvedHeight + " attachment");
            }
        }

        this.width = resolvedWidth;
        this.height = resolvedHeight;
        this.hasInputAttachments = inputAttachments;
        this.hasFeedbackLoop = feedbackLoop;
        this.hasUnusedColorSlot = unusedColorSlot;
        this.allSubpassesRenderable = allRenderable;
    }

    static Dx12RenderPassPlan create(RenderPassDescriptor descriptor) {
        RenderPassLayout layout = descriptor.layout();
        if (layout == null) {
            throw new IllegalArgumentException("render pass '"
                + (descriptor.label() == null ? "?" : descriptor.label().get())
                + "' has no RenderPassLayout");
        }
        return new Dx12RenderPassPlan(descriptor.label(), layout, descriptor.attachments(),
            descriptor.renderArea());
    }

    private static void checkIndex(int index, int attachmentCount, RenderPassLayout layout,
        RenderPassLayout.Subpass subpass, String kind) {
        if (index < RenderPassLayout.ATTACHMENT_UNUSED || index >= attachmentCount) {
            throw new IllegalArgumentException("render pass '" + layout.name() + "' subpass '"
                + subpass.name() + "' references " + kind + " attachment " + index
                + " (attachments: " + attachmentCount + ")");
        }
    }

    private static boolean contains(it.unimi.dsi.fastutil.bytes.ByteList colors, int index) {
        for (int i = 0; i < colors.size(); ++i) {
            if (colors.getByte(i) == index) {
                return true;
            }
        }
        return false;
    }

    /** Layout this plan executes. */
    RenderPassLayout layout() {
        return this.layout;
    }

    /** 26.4 descriptor label; empty when the descriptor carried none. Evaluated on demand. */
    String label() {
        if (this.labelSupplier == null) {
            return "";
        }
        String label = this.labelSupplier.get();
        return label == null ? "" : label;
    }

    List<RenderPassDescriptor.Attachment> attachments() {
        return this.attachments;
    }

    RenderPass.@Nullable RenderArea renderArea() {
        return this.renderArea;
    }

    int width() {
        return this.width;
    }

    int height() {
        return this.height;
    }

    int subpassCount() {
        return this.layout.subpasses().size();
    }

    int currentSubpassIndex() {
        return this.currentSubpass;
    }

    RenderPassLayout.Subpass subpass() {
        return this.layout.subpass(this.currentSubpass);
    }

    RenderPassLayout.Subpass subpass(int index) {
        return this.layout.subpass(index);
    }

    boolean isMultiSubpass() {
        return this.layout.subpasses().size() > 1;
    }

    boolean isLastSubpass() {
        return this.currentSubpass == this.subpassCount() - 1;
    }

    /** Advance to the next subpass; false when the last subpass is already active. */
    boolean advance() {
        if (this.isLastSubpass()) {
            return false;
        }
        ++this.currentSubpass;
        return true;
    }

    RenderPassDescriptor.Attachment attachment(int index) {
        return this.attachments.get(index);
    }

    /** Colour attachment indices of {@code subpassIndex}, preserving unused slots as -1. */
    List<Integer> colorAttachments(int subpassIndex) {
        var colors = this.subpass(subpassIndex).colorAttachments();
        List<Integer> out = new ArrayList<>(colors.size());
        for (int i = 0; i < colors.size(); ++i) {
            out.add((int) colors.getByte(i));
        }
        return out;
    }

    List<Integer> inputAttachments(int subpassIndex) {
        var inputs = this.subpass(subpassIndex).inputAttachments();
        List<Integer> out = new ArrayList<>(inputs.size());
        for (int i = 0; i < inputs.size(); ++i) {
            out.add((int) inputs.getByte(i));
        }
        return out;
    }

    int depthAttachment(int subpassIndex) {
        return this.subpass(subpassIndex).depthStencilAttachment();
    }

    boolean hasDepthAt(int subpassIndex) {
        return this.depthAttachment(subpassIndex) != RenderPassLayout.ATTACHMENT_UNUSED;
    }

    int firstFramebufferUse(int attachmentIndex) {
        return this.firstFramebufferUse[attachmentIndex];
    }

    /**
     * True when {@code subpassIndex}'s begin must apply {@code attachmentIndex}'s clear value: the
     * attachment's first colour/depth use is this subpass and it carries a clear value.
     */
    boolean shouldClear(int subpassIndex, int attachmentIndex) {
        return this.firstClearSubpass[attachmentIndex] == subpassIndex;
    }

    boolean hasClearValue(int attachmentIndex) {
        return this.firstClearSubpass[attachmentIndex] >= 0;
    }

    /**
     * 26.4 {@code Attachment.load()}. The emulation always treats it as load: D3D12 cannot discard
     * a render target's previous contents, and the contract calls those contents undefined, so any
     * value (including the stale one) is legal until the subpass writes it.
     */
    boolean loads(int attachmentIndex) {
        return this.attachmentLoad[attachmentIndex];
    }

    /**
     * 26.4 {@code Attachment.store()}. The emulation always stores: the next emulated subpass is a
     * new D3D12 pass, and OIT-style layouts read the previous stage's colour as an input attachment.
     * {@code store=false} is a tiling performance hint, never an observable image contract.
     */
    boolean stores(int attachmentIndex) {
        return this.attachmentStore[attachmentIndex];
    }

    int dontLoadCount() {
        int count = 0;
        for (int i = 0; i < this.attachmentLoad.length; ++i) {
            if (!this.attachmentLoad[i] && this.firstFramebufferUse[i] >= 0) {
                ++count;
            }
        }
        return count;
    }

    int dontStoreCount() {
        int count = 0;
        for (int i = 0; i < this.attachmentStore.length; ++i) {
            if (!this.attachmentStore[i] && this.firstFramebufferUse[i] >= 0) {
                ++count;
            }
        }
        return count;
    }

    boolean hasInputAttachments() {
        return this.hasInputAttachments;
    }

    boolean hasFeedbackLoop() {
        return this.hasFeedbackLoop;
    }

    boolean hasUnusedColorSlot() {
        return this.hasUnusedColorSlot;
    }

    boolean allSubpassesRenderable() {
        return this.allSubpassesRenderable;
    }

    String describeSubpass() {
        RenderPassLayout.Subpass subpass = this.subpass();
        return "index=" + this.currentSubpass + "/" + this.subpassCount()
            + " name='" + subpass.name() + "'"
            + " colors=" + this.colorAttachments(this.currentSubpass)
            + " inputs=" + this.inputAttachments(this.currentSubpass)
            + " depth=" + subpass.depthStencilAttachment();
    }

    @Override
    public String toString() {
        return "Dx12RenderPassPlan[layout='" + this.layout.name() + "', subpasses="
            + this.subpassCount() + ", attachments=" + this.attachments.size()
            + ", current=" + this.currentSubpass + ", inputAttachments=" + this.hasInputAttachments
            + ", feedbackLoop=" + this.hasFeedbackLoop
            + ", unusedColorSlot=" + this.hasUnusedColorSlot
            + ", allSubpassesRenderable=" + this.allSubpassesRenderable + "]";
    }
}
