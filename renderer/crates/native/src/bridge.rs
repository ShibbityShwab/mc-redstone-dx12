//! JNI adapters over [`crate::state`]: marshalling and the `IllegalStateException` error path.
//!
//! The frozen oracle threw `java.lang.IllegalStateException` from the `create*`/`map` exports
//! and returned the default value (`native/src/jni_bridge.cpp:26-29`); Java's resource
//! constructors rely on that (`Dx12GpuTexture`, `Dx12GpuBuffer`, `Dx12GpuSampler`,
//! `Dx12GpuTextureView` all check for a zero handle). This module reproduces the exception
//! contract while every panic still resolves through the generated export's
//! `ThrowRuntimeExAndDefault` policy, so no Rust panic can cross the JNI boundary.

#![allow(unsafe_code)] // `Env::new_direct_byte_buffer` is an unsafe JNI call.

use jni::Env;
use jni::errors::Result as JniResult;
use jni::strings::JNIString;
use jni::sys::{jfloat, jint, jlong, jobject, jstring};

use crate::state::{self, BridgeError};

/// The exception class the frozen JNI bridge used (`native/src/jni_bridge.cpp:27`).
pub(crate) const EXCEPTION_CLASS: &str = "java/lang/IllegalStateException";

/// Log the failure, throw `IllegalStateException` and tell the caller to return the default.
///
/// `throw_new` returns `Err(JavaException)` once the exception is pending — that *is* the success
/// case here, so the result is deliberately discarded. Returning `Ok` keeps the export's
/// `ErrorPolicy` from throwing a second `RuntimeException` over the pending one (the policy only
/// throws when `Env::exception_check()` is false).
pub(crate) fn fail(env: &mut Env<'_>, error: BridgeError) -> JniResult<()> {
    let message = error.to_string();
    redstone_diag::log(
        redstone_diag::Level::Error,
        format!("[dx12-native] {message}"),
    );
    let _ = env.throw_new(JNIString::new(EXCEPTION_CLASS), JNIString::new(message));
    Ok(())
}

/// `dx12CreateDevice`: adapter + feature level + resource self-test.
pub(crate) fn create_device(env: &mut Env<'_>) -> JniResult<jstring> {
    match state::create_device() {
        Ok(line) => Ok(env.new_string(line)?.into_raw()),
        Err(error) => {
            fail(env, error)?;
            Ok(std::ptr::null_mut())
        }
    }
}

/// `dx12GetCapabilities`: the oracle's one-line capability summary.
pub(crate) fn capabilities(env: &mut Env<'_>) -> JniResult<jstring> {
    Ok(env.new_string(state::capabilities())?.into_raw())
}

/// `dx12GetTimestampFrequency`: GPU timestamp ticks per second (0 before device creation).
pub(crate) fn timestamp_frequency() -> jlong {
    state::timestamp_frequency() as jlong
}

/// `dx12CreateTexture`.
pub(crate) fn create_texture(
    env: &mut Env<'_>,
    usage: jint,
    format: jint,
    width: jint,
    height: jint,
    depth_or_layers: jint,
    mip_levels: jint,
) -> JniResult<jlong> {
    match state::create_texture(usage, format, width, height, depth_or_layers, mip_levels) {
        Ok(handle) => Ok(handle as jlong),
        Err(error) => {
            fail(env, error)?;
            Ok(0)
        }
    }
}

/// `dx12CreateBuffer`.
pub(crate) fn create_buffer(env: &mut Env<'_>, usage: jint, size: jlong) -> JniResult<jlong> {
    match state::create_buffer(usage, size) {
        Ok(handle) => Ok(handle as jlong),
        Err(error) => {
            fail(env, error)?;
            Ok(0)
        }
    }
}

/// `dx12CreateSampler`.
pub(crate) fn create_sampler(
    env: &mut Env<'_>,
    address_u: jint,
    address_v: jint,
    min_filter: jint,
    mag_filter: jint,
    max_anisotropy: jint,
    max_lod: jfloat,
) -> JniResult<jlong> {
    match state::create_sampler(
        address_u,
        address_v,
        min_filter,
        mag_filter,
        max_anisotropy,
        max_lod,
    ) {
        Ok(handle) => Ok(handle as jlong),
        Err(error) => {
            fail(env, error)?;
            Ok(0)
        }
    }
}

/// `dx12CreateTextureView`.
pub(crate) fn create_texture_view(
    env: &mut Env<'_>,
    texture: jlong,
    base_mip: jint,
    mip_levels: jint,
) -> JniResult<jlong> {
    match state::create_texture_view(state::as_handle(texture), base_mip, mip_levels) {
        Ok(handle) => Ok(handle as jlong),
        Err(error) => {
            fail(env, error)?;
            Ok(0)
        }
    }
}

/// `dx12MapBuffer`: a direct `ByteBuffer` over the buffer's persistent mapping.
pub(crate) fn map_buffer(
    env: &mut Env<'_>,
    buffer: jlong,
    offset: jlong,
    length: jlong,
    read: bool,
    write: bool,
) -> JniResult<jobject> {
    let (pointer, length) =
        match state::map_buffer(state::as_handle(buffer), offset, length, read, write) {
            Ok(mapping) => mapping,
            Err(error) => {
                fail(env, error)?;
                return Ok(std::ptr::null_mut());
            }
        };
    // SAFETY: `state::map_buffer` validated `[offset, offset+length)` against the registered
    // buffer's declared size and against its MAP_READ/MAP_WRITE usage bits. The mapping is owned
    // by that buffer and stays live until the paired `dx12UnmapBuffer` (or the object's
    // destruction); the ABI makes retaining the ByteBuffer past that point the caller's bug
    // (`renderer/docs/ABI.md`, ByteBuffer note).
    let byte_buffer = unsafe { env.new_direct_byte_buffer(pointer, length)? };
    Ok(byte_buffer.into_raw())
}

/// `dx12UnmapBuffer`.
pub(crate) fn unmap_buffer(buffer: jlong) {
    state::unmap_buffer(state::as_handle(buffer));
}

/// `dx12DestroyResource`.
pub(crate) fn destroy_resource(handle: jlong) {
    state::destroy_resource(state::as_handle(handle));
}

/// `dx12RunDxrSmokeTest`: the DXR scene is W4, so the export reports that instead of failing.
///
/// Java logs the returned string (`Dx12Device` constructor line 157) and never inspects it, so a
/// clear "not wired yet" line is the honest ABI v1 behaviour; it becomes real when `redstone-rt`
/// lands.
pub(crate) const DXR_SMOKE_TEST_W4_NOTICE: &str = "DXR smoke test: not wired in W3 (Rust redstone-rt is W4) - BLAS/TLAS/RTPSO/DispatchRays/\
     readback pending";

/// `dx12RunDxrSmokeTest` string form.
pub(crate) fn dxr_smoke_test(env: &mut Env<'_>) -> JniResult<jstring> {
    Ok(env.new_string(DXR_SMOKE_TEST_W4_NOTICE)?.into_raw())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_exception_class_is_the_oracle_class() {
        assert_eq!(EXCEPTION_CLASS, "java/lang/IllegalStateException");
    }

    #[test]
    fn the_dxr_notice_names_the_wave_that_owns_the_feature() {
        assert!(DXR_SMOKE_TEST_W4_NOTICE.contains("W4"));
        assert!(DXR_SMOKE_TEST_W4_NOTICE.contains("redstone-rt"));
    }
}
