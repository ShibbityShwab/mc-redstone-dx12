package com.xgdt.dx12.dx12;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertTrue;

import java.util.List;
import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.Assumptions;
import org.junit.jupiter.api.Test;

/**
 * Adapter classification and refusal contract for the RDNA4-only product gate
 * ({@code docs/PRODUCT.md} §0.3, porting-manifest tier R0 "refuse, do not degrade").
 *
 * <p>The name table is deliberately duplicated in the Rust {@code adapter.rs} tests
 * ({@code shipping_rdna4_boards_classify_as_supported} and
 * {@code other_vendors_are_refused_even_when_they_are_the_largest_adapter}) so the native and Java
 * lanes cannot disagree about what "RDNA4-looking" means.
 */
final class AdapterGateTest {

    @AfterEach
    void clearOverride() {
        System.clearProperty(AdapterGate.ALLOW_UNSUPPORTED_PROPERTY);
    }

    @Test
    void shippingRdna4BoardsAreSupported() {
        for (String name : List.of(
            "AMD Radeon RX 9070 XT",
            "AMD Radeon RX 9070",
            "AMD Radeon RX 9060 XT",
            "AMD Radeon AI PRO R9700",
            "AMD Radeon(TM) RDNA4 Graphics")) {
            assertEquals(AdapterGate.AdapterClass.RDNA4, AdapterGate.classify(name), name);
            assertTrue(AdapterGate.classify(name).supported(), name);
            assertFalse(AdapterGate.requiresRefusal(AdapterGate.classify(name)), name);
        }
    }

    @Test
    void amdBoardsWithoutAnRdna4NameAreRefused() {
        for (String name : List.of(
            "AMD Radeon RX 7900 XTX",
            "AMD Radeon RX 6800 XT",
            "AMD Radeon(TM) Graphics",
            "AMD Radeon Pro W7900")) {
            assertEquals(AdapterGate.AdapterClass.AMD_NON_RDNA4, AdapterGate.classify(name), name);
            assertTrue(AdapterGate.requiresRefusal(AdapterGate.classify(name)), name);
        }
    }

    @Test
    void otherVendorsAreRefusedEvenWhenTheyAreTheLargestAdapter() {
        for (String name : List.of(
            "NVIDIA GeForce RTX 4090",
            "NVIDIA GeForce RTX 4070 Laptop GPU",
            "Intel(R) Arc(TM) B580 Graphics",
            "Intel(R) UHD Graphics 630",
            "Microsoft Direct3D 12 Virtual Adapter")) {
            assertEquals(AdapterGate.AdapterClass.NON_AMD, AdapterGate.classify(name), name);
            assertTrue(AdapterGate.requiresRefusal(AdapterGate.classify(name)), name);
        }
    }

    @Test
    void softwareAdaptersAreRefusedEvenWhenTheNameMentionsAmd() {
        assertEquals(AdapterGate.AdapterClass.SOFTWARE,
            AdapterGate.classify("AMD Radeon RX 9070 XT (WARP)"));
        assertEquals(AdapterGate.AdapterClass.SOFTWARE,
            AdapterGate.classify("Microsoft Basic Render Driver"));
        assertTrue(AdapterGate.requiresRefusal(AdapterGate.classify("Microsoft Basic Render Driver")));
    }

    @Test
    void unknownOrMissingNamesAreRefusedRatherThanAssumedSupported() {
        assertEquals(AdapterGate.AdapterClass.UNKNOWN, AdapterGate.classify(null));
        assertEquals(AdapterGate.AdapterClass.UNKNOWN, AdapterGate.classify("   "));
        assertEquals(AdapterGate.AdapterClass.UNKNOWN, AdapterGate.classify("Some Future GPU 1234"));
        assertTrue(AdapterGate.requiresRefusal(AdapterGate.AdapterClass.UNKNOWN));
    }

    @Test
    void theVendorIdOverloadIsAuthoritativeWhenItIsKnown() {
        // Vendor 0x1002 + an RDNA4 name is the only supported combination, exactly like Rust.
        assertEquals(AdapterGate.AdapterClass.RDNA4,
            AdapterGate.classify(AdapterGate.AMD_VENDOR_ID, "AMD Radeon RX 9070 XT"));
        assertEquals(AdapterGate.AdapterClass.AMD_NON_RDNA4,
            AdapterGate.classify(AdapterGate.AMD_VENDOR_ID, "AMD Radeon RX 7900 XTX"));
        // A non-AMD vendor id refuses even a name that mentions AMD (a renaming/OEM edge case).
        assertEquals(AdapterGate.AdapterClass.NON_AMD,
            AdapterGate.classify(0x10DE, "AMD Radeon RX 9070 XT"));
        // WARP can borrow any vendor id; software wins, exactly like Rust.
        assertEquals(AdapterGate.AdapterClass.SOFTWARE,
            AdapterGate.classify(AdapterGate.AMD_VENDOR_ID, "Microsoft Basic Render Driver"));
        // 0 means "unknown vendor": fall back to the name heuristic.
        assertEquals(AdapterGate.AdapterClass.RDNA4, AdapterGate.classify(0, "AMD Radeon RX 9070 XT"));
    }

    @Test
    void theRefusalMessageIsTheProductStatement() {
        String refusal = AdapterGate.refusalMessage("NVIDIA GeForce RTX 4090", AdapterGate.AdapterClass.NON_AMD);
        assertTrue(refusal.contains(AdapterGate.REQUIREMENT_TEXT), refusal);
        assertTrue(refusal.contains("NVIDIA GeForce RTX 4090"), refusal);
        assertTrue(refusal.contains("does not fall back to the OpenGL or Vulkan renderer"), refusal);
        assertTrue(refusal.contains(AdapterGate.ALLOW_UNSUPPORTED_ENV + "=1"), refusal);
        assertTrue(refusal.contains("Radeon RX 9000 series"), refusal);

        String amd = AdapterGate.refusalMessage("AMD Radeon RX 7900 XTX",
            AdapterGate.AdapterClass.AMD_NON_RDNA4);
        assertTrue(amd.contains("not RDNA4"), amd);
        assertTrue(amd.contains(AdapterGate.REQUIREMENT_TEXT), amd);
    }

    @Test
    void theNativeGateRefusalIsRecognisedThroughTheJniWrapper() {
        IllegalStateException nativeFailure = new IllegalStateException(
            "dx12 device: unsupported GPU: adapter \"Intel(R) Arc(TM) B580 Graphics\" "
                + "(vendor=0x8086, class=non-amd); " + AdapterGate.REQUIREMENT_TEXT + "; ...");
        assertTrue(AdapterGate.isUnsupportedGpuFailure(nativeFailure));
        assertTrue(AdapterGate.isUnsupportedGpuFailure(
            new RuntimeException("DX12 self-test failed", nativeFailure)));
        assertFalse(AdapterGate.isUnsupportedGpuFailure(
            new IllegalStateException("dx12 device: CreateCommandQueue failed: HRESULT 0x80070005")));
        assertFalse(AdapterGate.isUnsupportedGpuFailure(null));
    }

    @Test
    void theDocumentedOverrideIsOffByDefaultAndOnWhenSet() {
        Assumptions.assumeTrue(
            !envFlagSet(), "DX12_ALLOW_UNSUPPORTED_ADAPTER is set in this environment");
        assertFalse(AdapterGate.allowUnsupportedAdapter(), "a normal install must enforce the gate");

        System.setProperty(AdapterGate.ALLOW_UNSUPPORTED_PROPERTY, "true");
        assertTrue(AdapterGate.allowUnsupportedAdapter());

        System.setProperty(AdapterGate.ALLOW_UNSUPPORTED_PROPERTY, "1");
        assertTrue(AdapterGate.allowUnsupportedAdapter());

        System.setProperty(AdapterGate.ALLOW_UNSUPPORTED_PROPERTY, "0");
        assertFalse(AdapterGate.allowUnsupportedAdapter());
    }

    private static boolean envFlagSet() {
        String value = System.getenv(AdapterGate.ALLOW_UNSUPPORTED_ENV);
        return value != null && (value.startsWith("1") || value.equalsIgnoreCase("true"));
    }
}
