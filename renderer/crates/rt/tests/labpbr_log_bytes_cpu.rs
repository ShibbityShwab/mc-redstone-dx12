//! CPU contracts for the LabPBR t14 upload breadcrumb byte count.
//!
//! The runtime atlas is sized by the transmitted width/height (4096x4096 for the production
//! pack, 2048x2048 for the synthetic fixture). The log must report the actual RGBA8 byte count
//! from those dimensions, never the fixed 2048x2048 constant.

use redstone_rt::rtpso::{PATH_TRACE_LABPBR_EMISSIVE_ATLAS_BYTES, labpbr_rgba8_atlas_bytes};

#[test]
fn labpbr_rgba8_atlas_bytes_uses_actual_dimensions_and_is_overflow_safe() {
    assert_eq!(labpbr_rgba8_atlas_bytes(2048, 2048), Some(16_777_216));
    assert_eq!(labpbr_rgba8_atlas_bytes(4096, 4096), Some(67_108_864));
    assert_eq!(labpbr_rgba8_atlas_bytes(4096, 2048), Some(33_554_432));
    assert_eq!(labpbr_rgba8_atlas_bytes(1, 1), Some(4));
    assert_eq!(labpbr_rgba8_atlas_bytes(0, 4096), None);
    assert_eq!(labpbr_rgba8_atlas_bytes(4096, 0), None);
    assert_eq!(labpbr_rgba8_atlas_bytes(u32::MAX, u32::MAX), None);
    // The pre-existing default-fixture constants stay stable for the 2048x2048 GPU probes.
    assert_eq!(PATH_TRACE_LABPBR_EMISSIVE_ATLAS_BYTES, 16_777_216);
}

#[test]
fn labpbr_emissive_upload_log_uses_the_computed_atlas_byte_count() {
    let source = include_str!("../src/rtpso.rs").replace("\r\n", "\n");
    let start = source
        .find("LabPBR emissive atlas uploaded:")
        .expect("t14 upload log token moved");
    let tail = &source[start..(start + 400).min(source.len())];
    assert!(
        tail.contains("{atlas_bytes} bytes"),
        "t14 upload log must report the computed atlas byte count"
    );
    assert!(
        !tail.contains("PATH_TRACE_LABPBR_EMISSIVE_ATLAS_BYTES"),
        "t14 upload log must not report the fixed 2048x2048 byte constant"
    );
    let normalized = source.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        normalized.contains("let atlas_bytes = labpbr_rgba8_atlas_bytes(width, height)"),
        "upload validation and the t14 log must share the actual-dimension byte calculation"
    );
}
