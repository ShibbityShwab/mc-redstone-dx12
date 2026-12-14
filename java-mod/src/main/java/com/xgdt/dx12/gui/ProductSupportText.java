package com.xgdt.dx12.gui;

import com.xgdt.dx12.dx12.AdapterGate;

/**
 * The product-support copy shown by the settings screen and shipped in the mod metadata.
 *
 * <p>Pure Java (no Minecraft types) so the wording is unit-tested. It replaces the old support
 * headline that congratulated <em>any</em> feature-level-12_2 GPU with "fully supports all
 * DirectX 12 features" — a false claim for an RDNA4-only product (see
 * {@code docs/RDNA4-AUDIT-2026-12-14.md} §1.3/§4).
 *
 * <p>Every situation states the hardware requirement and the refusal policy; the capability
 * list below it is informational only.
 */
public final class ProductSupportText {

    /**
     * The mod-list description shipped in {@code fabric.mod.json}.
     *
     * <p>A unit test asserts the resource file's {@code description} equals this constant, so the
     * two cannot drift. It must not promise "AMD RDNA" support or say NVIDIA/Intel paths are
     * "being removed": this product is RDNA4-only and refuses other GPUs today.
     */
    public static final String MOD_DESCRIPTION =
        "AMD RDNA4-only Direct3D 12 renderer for Minecraft: Java Edition 26.4 (Fabric). Replaces the "
            + "client's GPU backend with a native D3D12 renderer and the AMD FidelityFX Redstone stack "
            + "(FSR 4 upscaling, Frame Generation, Ray Regeneration, Radiance Caching) plus hardware "
            + "ray-traced sun shadows. Requires an AMD RDNA4 GPU (Radeon RX 9000 series or Radeon AI PRO "
            + "R9700) and the AMD FidelityFX SDK 2.4 runtime; non-RDNA4 GPUs are refused rather than "
            + "falling back to OpenGL or Vulkan. Experimental; not affiliated with Mojang, Microsoft or AMD.";

    /** What the support page should say about the current device. */
    public enum Situation {
        /** DirectX 12 on an AMD RDNA4 board: the supported product configuration. */
        SUPPORTED,
        /** DirectX 12 on a GPU the gate refuses (and the documented override let it start). */
        OVERRIDE_ACTIVE,
        /** DirectX 12 on an unsupported GPU without the override: should be unreachable. */
        UNSUPPORTED,
        /** Some other renderpearl backend is active (only reachable with the override). */
        NOT_DIRECTX12,
        /** The DirectX 12 backend is active but its capability line could not be read. */
        CAPABILITIES_UNREADABLE,
    }

    private ProductSupportText() {
    }

    /**
     * Decide which support situation applies.
     *
     * @param directX12Active the active backend is DX12
     * @param capabilitiesRead {@code dx12GetCapabilities()} parsed successfully
     * @param adapterClass classification of the active adapter
     * @param override the documented unsupported-adapter override is active
     * @return the situation to render
     */
    public static Situation situation(boolean directX12Active, boolean capabilitiesRead,
        AdapterGate.AdapterClass adapterClass, boolean override) {
        if (!directX12Active) {
            return Situation.NOT_DIRECTX12;
        }
        if (!capabilitiesRead) {
            return Situation.CAPABILITIES_UNREADABLE;
        }
        if (!AdapterGate.requiresRefusal(adapterClass)) {
            return Situation.SUPPORTED;
        }
        return override ? Situation.OVERRIDE_ACTIVE : Situation.UNSUPPORTED;
    }

    /**
     * The support headline (no GPU name; the page prints "GPU: …" underneath).
     *
     * <p>Every string contains {@link AdapterGate#REQUIREMENT_TEXT}, so the requirement is visible
     * in all states, including the supported one.
     *
     * @param chinese whether the game language is Chinese
     * @param situation result of {@link #situation(boolean, boolean, AdapterGate.AdapterClass, boolean)}
     * @param backendName the active backend name (used by {@link Situation#NOT_DIRECTX12})
     * @return the headline text
     */
    public static String headline(boolean chinese, Situation situation, String backendName) {
        String requirement = AdapterGate.REQUIREMENT_TEXT;
        return switch (situation) {
            case SUPPORTED -> chinese
                ? "检测到 AMD RDNA4。本构建仅支持 AMD RDNA4 + AMD FidelityFX SDK 2.4（" + requirement + "）。"
                : "AMD RDNA4 detected. This build supports AMD RDNA4 with the AMD FidelityFX SDK 2.4 "
                    + "\"Redstone\" stack only (" + requirement + ").";
            case OVERRIDE_ACTIVE -> chinese
                ? "不受支持的显卡：当前配置不是受支持的产品路径（" + requirement
                    + "）。已启用不支持的适配器覆盖，仅供 oracle/对照测试。"
                : "Unsupported GPU: this is not a supported product configuration (" + requirement
                    + "). The unsupported-adapter override is active; oracle/parity use only.";
            case UNSUPPORTED -> chinese
                ? "不受支持的显卡（" + requirement + "）。非 RDNA4 显卡不受支持，也不会回退到 OpenGL/Vulkan。"
                : "Unsupported GPU (" + requirement + "). Non-RDNA4 GPUs are not supported and this "
                    + "product does not fall back to OpenGL or Vulkan.";
            case NOT_DIRECTX12 -> chinese
                ? "当前未运行 DirectX 12 后端（" + safeBackend(backendName) + "）。本产品需要 AMD RDNA4 上的 "
                    + "DirectX 12 后端（" + requirement + "）。"
                : "The DirectX 12 backend is not active (" + safeBackend(backendName)
                    + "). This product requires DirectX 12 on AMD RDNA4 (" + requirement + ").";
            case CAPABILITIES_UNREADABLE -> chinese
                ? "无法读取 DirectX 12 能力信息。本产品要求 AMD RDNA4 + AMD FidelityFX SDK 2.4（"
                    + requirement + "）。"
                : "Unable to read DirectX 12 capability information. This product requires " + requirement + ".";
        };
    }

    /** The always-visible requirement line under the support headline. */
    public static String requirementLine(boolean chinese) {
        return chinese
            ? "支持范围：AMD RDNA4（Radeon RX 9000 系列 / Radeon AI PRO R9700）+ AMD FidelityFX SDK 2.4；"
                + "其他显卡会被拒绝，不会回退到 OpenGL/Vulkan。"
            : "Supported: AMD RDNA4 (Radeon RX 9000 series / Radeon AI PRO R9700) + AMD FidelityFX "
                + "SDK 2.4; other GPUs are refused, never replaced by OpenGL/Vulkan.";
    }

    /** Title of the detected-capability list (not a support claim). */
    public static String capabilitiesHeader(boolean chinese) {
        return chinese ? "Direct3D 12 检测到的能力" : "Detected Direct3D 12 capabilities";
    }

    private static String safeBackend(String backendName) {
        return backendName == null || backendName.isBlank() ? "unknown" : backendName;
    }
}
