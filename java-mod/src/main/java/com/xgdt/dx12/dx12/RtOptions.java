package com.xgdt.dx12.dx12;

import java.util.Locale;

/**
 * Runtime opt-in switches shared by the Java and Rust sides of the RT experiments.
 *
 * <p>{@code DX12_RT_COMPOSITE=1} (also {@code on}/{@code true}/{@code yes}, trimmed,
 * case-insensitive; default <b>off</b>) enables the 2026-12-14 RT-composite contract:
 *
 * <ul>
 *   <li>the Java composite fetches its 1:1 visibility/denoised/reflection inputs with
 *       {@code Load(position.xy)} instead of a filtered {@code Sample}, and guards that every
 *       input is the render-target size;</li>
 *   <li>{@link BlockMaterialLibrary} sets flag bit 3 on leaves rows;</li>
 *   <li>the Rust G-buffer writes AMD's normalized material id/3 and the RR prepare/resolve
 *       pair switches to the unmodulated DIRECT_DIFFUSE contract. Those Rust consumers read
 *       the same environment variable independently.</li>
 * </ul>
 *
 * <p>With the variable unset or off, every helper here returns the shipped shader text
 * unchanged and the material flags are byte-identical to the pre-opt-in upload.
 */
public final class RtOptions {
    /** Environment variable read once at class initialization. */
    public static final String RT_COMPOSITE_ENV = "DX12_RT_COMPOSITE";

    /** True when the RT-composite opt-in is enabled for this process. */
    public static final boolean RT_COMPOSITE = flag(System.getenv(RT_COMPOSITE_ENV));

    static {
        if (RT_COMPOSITE) {
            System.err.println("[rt-composite] opt-in enabled via " + RT_COMPOSITE_ENV
                + "=1: Java composite Load reads + 1:1 guard; Rust G-buffer material id/3 and"
                + " RR direct-diffuse unmodulated contract read the same variable");
            System.err.flush();
        }
    }

    private RtOptions() {
    }

    /** Parse one switch: {@code 1/on/true/yes} (trimmed, case-insensitive) is on; else off. */
    static boolean flag(String value) {
        if (value == null) {
            return false;
        }
        switch (value.trim().toLowerCase(Locale.ROOT)) {
            case "1":
            case "on":
            case "true":
            case "yes":
                return true;
            default:
                return false;
        }
    }

    /**
     * Rewrite the composite's filtered 1:1 reads to exact-pixel {@code Load} reads.
     *
     * <p>Pure string transform, called only when {@link #RT_COMPOSITE} is true. {@code SceneColor}
     * keeps its pixel-centre {@code Sample}. The Rust test pins the same three replacements at the
     * source level.
     */
    static String compositeLoadReads(String shader) {
        return shader
            .replace("Visibility.Sample(InSampler, uv).r",
                "Visibility.Load(int3((int2)position.xy, 0)).r")
            .replace("Denoised.Sample(InSampler, uv).r",
                "Denoised.Load(int3((int2)position.xy, 0)).r")
            .replace("Reflections.Sample(InSampler, uv)",
                "Reflections.Load(int3((int2)position.xy, 0))");
    }
}
