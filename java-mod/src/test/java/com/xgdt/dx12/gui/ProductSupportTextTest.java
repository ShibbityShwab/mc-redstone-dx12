package com.xgdt.dx12.gui;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNotEquals;
import static org.junit.jupiter.api.Assertions.assertTrue;

import com.xgdt.dx12.dx12.AdapterGate;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.regex.Matcher;
import java.util.regex.Pattern;
import org.junit.jupiter.api.Test;

/**
 * Product-support copy contract.
 *
 * <p>The 2026-12-14 audit found the settings support page congratulating any feature-level-12_2
 * GPU ("Your GPU fully supports all DirectX 12 features!") and the mod description promising
 * "AMD RDNA" support with NVIDIA/Intel paths "being removed" — both false for an RDNA4-only
 * product ({@code docs/RDNA4-AUDIT-2026-12-14.md} §4, {@code docs/PRODUCT.md} §0.3). These tests
 * pin the replacement copy and the shipped {@code fabric.mod.json} description.
 */
final class ProductSupportTextTest {

    private static final String[] FORBIDDEN_CLAIMS = {
        "Congratulations",
        "congratulate",
        "fully supports all DirectX 12",
        "all DirectX 12 features",
        "恭喜",
        "完全支持",
        "所有特性",
        "全部特性",
        "DX12 Ultimate",
        "DX12 Ultimate 特性",
    };

    @Test
    void everySituationStatesTheHardwareRequirement() {
        for (ProductSupportText.Situation situation : ProductSupportText.Situation.values()) {
            for (boolean chinese : new boolean[] { false, true }) {
                String headline = ProductSupportText.headline(chinese, situation, "OpenGL");
                assertTrue(headline.contains(AdapterGate.REQUIREMENT_TEXT),
                    situation + "/" + chinese + ": " + headline);
            }
        }
        for (boolean chinese : new boolean[] { false, true }) {
            String requirement = ProductSupportText.requirementLine(chinese);
            assertTrue(requirement.contains("RDNA4"), requirement);
            assertTrue(requirement.contains("Radeon RX 9000"), requirement);
            assertTrue(requirement.contains("OpenGL"), requirement);
        }
    }

    @Test
    void noSituationRepeatsTheMisleadingAllFeaturesClaim() {
        for (ProductSupportText.Situation situation : ProductSupportText.Situation.values()) {
            for (boolean chinese : new boolean[] { false, true }) {
                String headline = ProductSupportText.headline(chinese, situation, "OpenGL");
                for (String forbidden : FORBIDDEN_CLAIMS) {
                    assertFalse(headline.contains(forbidden),
                        situation + "/" + chinese + " still ships \"" + forbidden + "\": " + headline);
                }
            }
        }
        for (boolean chinese : new boolean[] { false, true }) {
            String header = ProductSupportText.capabilitiesHeader(chinese);
            assertFalse(header.contains("Ultimate"), header);
            assertTrue(header.contains("Direct3D 12"), header);
        }
    }

    @Test
    void theUnsupportedCopySaysUnsupportedAndNeverPromisesAFallback() {
        boolean chinese = false;
        String supported = ProductSupportText.headline(chinese, ProductSupportText.Situation.SUPPORTED, "DX12");
        String unsupported = ProductSupportText.headline(chinese,
            ProductSupportText.Situation.UNSUPPORTED, "DX12");
        String override = ProductSupportText.headline(chinese,
            ProductSupportText.Situation.OVERRIDE_ACTIVE, "DX12");
        String notDx12 = ProductSupportText.headline(chinese,
            ProductSupportText.Situation.NOT_DIRECTX12, "Vulkan");
        String unreadable = ProductSupportText.headline(chinese,
            ProductSupportText.Situation.CAPABILITIES_UNREADABLE, "DX12");

        assertTrue(supported.contains("AMD RDNA4 detected"), supported);
        assertTrue(unsupported.contains("Unsupported GPU"), unsupported);
        assertTrue(unsupported.contains("does not fall back to OpenGL or Vulkan"), unsupported);
        assertTrue(override.contains("override"), override);
        assertTrue(override.contains("not a supported product configuration"), override);
        assertTrue(notDx12.contains("Vulkan"), notDx12);
        assertTrue(notDx12.contains("requires DirectX 12"), notDx12);
        assertTrue(unreadable.contains("Unable to read"), unreadable);
        assertNotEquals(supported, unsupported);
    }

    @Test
    void situationMappingFollowsTheGateAndTheOverride() {
        assertEquals(ProductSupportText.Situation.NOT_DIRECTX12,
            ProductSupportText.situation(false, false, AdapterGate.AdapterClass.RDNA4, false));
        assertEquals(ProductSupportText.Situation.CAPABILITIES_UNREADABLE,
            ProductSupportText.situation(true, false, AdapterGate.AdapterClass.RDNA4, false));
        assertEquals(ProductSupportText.Situation.SUPPORTED,
            ProductSupportText.situation(true, true, AdapterGate.AdapterClass.RDNA4, false));
        assertEquals(ProductSupportText.Situation.UNSUPPORTED,
            ProductSupportText.situation(true, true, AdapterGate.AdapterClass.NON_AMD, false));
        assertEquals(ProductSupportText.Situation.OVERRIDE_ACTIVE,
            ProductSupportText.situation(true, true, AdapterGate.AdapterClass.NON_AMD, true));
        assertEquals(ProductSupportText.Situation.UNSUPPORTED,
            ProductSupportText.situation(true, true, AdapterGate.AdapterClass.UNKNOWN, false));
    }

    @Test
    void theShippedModDescriptionMatchesTheTestedCopy() throws Exception {
        Path manifest = Path.of("src", "main", "resources", "fabric.mod.json");
        assertTrue(Files.isRegularFile(manifest),
            "expected " + manifest.toAbsolutePath() + "; run the tests from java-mod/");
        String json = Files.readString(manifest, StandardCharsets.UTF_8);
        Matcher matcher = Pattern.compile("\"description\"\\s*:\\s*\"(.*?)\"", Pattern.DOTALL)
            .matcher(json);
        assertTrue(matcher.find(), "fabric.mod.json has no description");
        assertEquals(ProductSupportText.MOD_DESCRIPTION, matcher.group(1),
            "fabric.mod.json description must equal ProductSupportText.MOD_DESCRIPTION");

        assertTrue(ProductSupportText.MOD_DESCRIPTION.contains("AMD RDNA4-only"),
            ProductSupportText.MOD_DESCRIPTION);
        assertFalse(ProductSupportText.MOD_DESCRIPTION.contains("being removed"),
            "the shipped description must not imply NVIDIA/Intel paths still exist");
        assertFalse(ProductSupportText.MOD_DESCRIPTION.contains("RDNA 4 for the full feature set"),
            "the shipped description must not promise a partial-feature RDNA tier");
        assertTrue(ProductSupportText.MOD_DESCRIPTION.contains("refused"),
            ProductSupportText.MOD_DESCRIPTION);
    }
}
