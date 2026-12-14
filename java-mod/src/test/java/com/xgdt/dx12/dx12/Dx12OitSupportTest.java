package com.xgdt.dx12.dx12;

import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertTrue;

import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.BeforeEach;
import org.junit.jupiter.api.Test;

/**
 * The OIT refusal decision must be explicit and testable: 26.4's improved transparency needs
 * Vulkan input attachments that the D3D12 backend cannot bind, so the adapter forces the classic
 * sorted-translucency path while a DX12 device is active, with a documented diagnosis override.
 *
 * <p>The env var is not set in CI; the property takes precedence in {@code allowOitOverride()}, so
 * these tests are hermetic even if a developer has {@code DX12_ALLOW_OIT=1} exported.
 */
final class Dx12OitSupportTest {

    @BeforeEach
    void reset() {
        Dx12OitSupport.resetForTest();
        System.clearProperty(Dx12OitSupport.ALLOW_OIT_PROPERTY);
    }

    @AfterEach
    void tearDown() {
        reset();
    }

    @Test
    void vanillaOitIsUntouchedBeforeTheDx12DeviceExists() {
        System.setProperty(Dx12OitSupport.ALLOW_OIT_PROPERTY, "false");
        assertFalse(Dx12OitSupport.isBackendActive());
        assertFalse(Dx12OitSupport.refuseImprovedTransparency(),
            "the mixin must be invisible to a Vulkan/OpenGL override-lane run");
    }

    @Test
    void anActiveDx12BackendRefusesImprovedTransparency() {
        System.setProperty(Dx12OitSupport.ALLOW_OIT_PROPERTY, "false");
        Dx12OitSupport.noteBackendActive();
        assertTrue(Dx12OitSupport.refuseImprovedTransparency());
        assertTrue(Dx12OitSupport.refuseImprovedTransparency(),
            "the refusal is sticky for the session");
    }

    @Test
    void theDiagnosisOverrideKeepsVanillaOit() {
        System.setProperty(Dx12OitSupport.ALLOW_OIT_PROPERTY, "true");
        Dx12OitSupport.noteBackendActive();
        assertTrue(Dx12OitSupport.allowOitOverride());
        assertFalse(Dx12OitSupport.refuseImprovedTransparency(),
            "DX12_ALLOW_OIT=1 must leave the option alone so the refused pass is observable");
    }

    @Test
    void theOverrideAcceptsOneAndTrueButNotZero() {
        System.setProperty(Dx12OitSupport.ALLOW_OIT_PROPERTY, "1");
        assertTrue(Dx12OitSupport.allowOitOverride());
        Dx12OitSupport.resetForTest();
        System.setProperty(Dx12OitSupport.ALLOW_OIT_PROPERTY, "0");
        assertFalse(Dx12OitSupport.allowOitOverride());
        System.clearProperty(Dx12OitSupport.ALLOW_OIT_PROPERTY);
        // With no property, an unset environment means "no override"; do not assert false here if
        // a developer exported DX12_ALLOW_OIT for a diagnosis run.
    }
}
