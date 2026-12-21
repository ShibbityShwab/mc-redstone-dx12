package com.xgdt.dx12.dx12;

/**
 * Fresh-JVM probe used by {@link PathTraceCarrierExposureTest} to read the generated guided and
 * full-primary shader sources with an environment switch actually set before class
 * initialization. Not a JUnit test: it is launched as a subprocess and writes only the two
 * generated sources between plain-text markers.
 */
final class PathTraceCarrierExposureProbe {
    private PathTraceCarrierExposureProbe() {
    }

    public static void main(String[] args) {
        System.out.print("<<<COMPOSITE>>>");
        System.out.print(Dx12PathTracePass.compositeSource());
        System.out.print("<<<FULL>>>");
        System.out.print(Dx12PathTracePass.fullPrimarySource());
        System.out.print("<<<END>>>");
        System.out.flush();
    }
}
