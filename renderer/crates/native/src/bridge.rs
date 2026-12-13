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
use jni::objects::{JByteBuffer, JIntArray};
use jni::strings::JNIString;
use jni::sys::{JNI_FALSE, JNI_TRUE, jboolean, jfloat, jint, jintArray, jlong, jobject, jstring};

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

/// Log a failure without throwing.
///
/// The surface exports are the ABI's fail-soft half: `dx12CreateSurface` returns 0,
/// `dx12ConfigureSurface`/`dx12AcquireSurface` return false, `dx12BlitSurface`/
/// `dx12PresentSurface` return nothing. Java's `Dx12GpuSurface` treats each of those as "the
/// surface is invalid this frame" (the oracle's `jni_bridge_p5.cpp:47-105` only logged too), and
/// throwing here would skip that recovery path and turn a resize into a crash.
fn report(error: BridgeError) {
    redstone_diag::log(
        redstone_diag::Level::Error,
        format!("[dx12-native] {error}"),
    );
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

// -- command encoders --------------------------------------------------------

/// `dx12CreateCommandEncoder`: a W2 `CommandContext` behind a registry handle.
pub(crate) fn create_command_encoder(env: &mut Env<'_>) -> JniResult<jlong> {
    match state::create_command_encoder() {
        Ok(handle) => Ok(handle as jlong),
        Err(error) => {
            fail(env, error)?;
            Ok(0)
        }
    }
}

/// `dx12DestroyCommandEncoder`: best-effort, never throws (Java `close()` paths).
pub(crate) fn destroy_command_encoder(handle: jlong) {
    state::destroy_command_encoder(state::as_handle(handle));
}

// -- graphics pipelines ------------------------------------------------------

/// `dx12CreateGraphicsPipeline`: parse the packed descriptor, compile and build.
///
/// A malformed descriptor throws `IllegalStateException` with the byte offset of the offending
/// field; a shader/PSO failure logs and returns `0`, which `Dx12Device.compilePipeline` treats as
/// "pipeline skipped for this session, non-fatal" (the 26.4 optional pipelines rely on it).
pub(crate) fn create_graphics_pipeline(env: &mut Env<'_>, desc: jobject) -> JniResult<jlong> {
    if desc.is_null() {
        fail(
            env,
            BridgeError::Argument {
                message: "dx12CreateGraphicsPipeline: descriptor ByteBuffer is null".to_owned(),
            },
        )?;
        return Ok(0);
    }
    // SAFETY: `desc` is this export's `jobject` argument, a live local reference for the call.
    let buffer = unsafe { JByteBuffer::from_raw(env, desc) };
    let pointer = match env.get_direct_buffer_address(&buffer) {
        Ok(pointer) => pointer,
        Err(error) => {
            fail(
                env,
                BridgeError::Argument {
                    message: format!(
                        "dx12CreateGraphicsPipeline: descriptor is not a direct ByteBuffer ({error})"
                    ),
                },
            )?;
            return Ok(0);
        }
    };
    let capacity = match env.get_direct_buffer_capacity(&buffer) {
        Ok(capacity) => capacity,
        Err(error) => {
            fail(
                env,
                BridgeError::Argument {
                    message: format!(
                        "dx12CreateGraphicsPipeline: descriptor capacity is unreadable ({error})"
                    ),
                },
            )?;
            return Ok(0);
        }
    };
    // SAFETY: `pointer`/`capacity` describe the direct buffer's memory, which the JVM keeps alive
    // for the duration of this call (the argument is reachable from the caller's frame). The
    // slice is read-only and does not outlive the call.
    let bytes = unsafe { std::slice::from_raw_parts(pointer, capacity) };
    match state::create_graphics_pipeline(bytes) {
        Ok(handle) => Ok(handle as jlong),
        Err(error) => {
            fail(env, error)?;
            Ok(0)
        }
    }
}

/// `dx12DestroyPipeline`: best-effort, never throws (the Java `close()` path).
pub(crate) fn destroy_pipeline(pipeline: jlong) {
    state::destroy_pipeline(state::as_handle(pipeline));
}

/// `dx12SetPipeline`: `false` (with a logged error) instead of throwing, because the Java render
/// pass treats a failed bind as "skip this pass" and must not die mid-frame.
pub(crate) fn set_pipeline(
    _env: &mut Env<'_>,
    ctx: jlong,
    pipeline: jlong,
    has_depth: bool,
) -> JniResult<jboolean> {
    match state::set_pipeline(state::as_handle(ctx), state::as_handle(pipeline), has_depth) {
        Ok(()) => Ok(JNI_TRUE),
        Err(error) => {
            report(error);
            Ok(JNI_FALSE)
        }
    }
}

/// `dx12BeginCommandList` / `dx12BeginCommandListWithWait`.
pub(crate) fn begin_command_list(
    env: &mut Env<'_>,
    handle: jlong,
    wait_for_value: Option<jlong>,
) -> JniResult<()> {
    let wait_for_value = match wait_for_value {
        Some(value) => match u64::try_from(value) {
            Ok(value) => Some(value),
            Err(_) => {
                fail(
                    env,
                    BridgeError::Argument {
                        message: format!("waitForValue must not be negative (got {value})"),
                    },
                )?;
                return Ok(());
            }
        },
        None => None,
    };
    match state::begin_command_list(state::as_handle(handle), wait_for_value) {
        Ok(()) => Ok(()),
        Err(error) => {
            fail(env, error)?;
            Ok(())
        }
    }
}

/// `dx12EndCommandList`.
pub(crate) fn end_command_list(env: &mut Env<'_>, handle: jlong) -> JniResult<()> {
    match state::end_command_list(state::as_handle(handle)) {
        Ok(()) => Ok(()),
        Err(error) => {
            fail(env, error)?;
            Ok(())
        }
    }
}

/// `dx12Submit`: returns the queue-fence value of the submission (0 with a pending exception).
pub(crate) fn submit(env: &mut Env<'_>, handle: jlong) -> JniResult<jlong> {
    match state::submit(state::as_handle(handle)) {
        Ok(value) => Ok(value as jlong),
        Err(error) => {
            fail(env, error)?;
            Ok(0)
        }
    }
}

/// `dx12IsListOpen`.
pub(crate) fn is_list_open(env: &mut Env<'_>, handle: jlong) -> JniResult<jboolean> {
    match state::is_list_open(state::as_handle(handle)) {
        Ok(true) => Ok(JNI_TRUE),
        Ok(false) => Ok(JNI_FALSE),
        Err(error) => {
            fail(env, error)?;
            Ok(JNI_FALSE)
        }
    }
}

/// `dx12GetFenceValue`.
pub(crate) fn fence_value(env: &mut Env<'_>, handle: jlong) -> JniResult<jlong> {
    match state::fence_value(state::as_handle(handle)) {
        Ok(value) => Ok(value as jlong),
        Err(error) => {
            fail(env, error)?;
            Ok(0)
        }
    }
}

/// `dx12WaitForFence`: `false` on timeout (no exception, the ABI contract).
pub(crate) fn wait_for_fence(
    env: &mut Env<'_>,
    handle: jlong,
    value: jlong,
    timeout_ns: jlong,
) -> JniResult<jboolean> {
    let value = match u64::try_from(value) {
        Ok(value) => value,
        Err(_) => {
            fail(
                env,
                BridgeError::Argument {
                    message: format!("fence value must not be negative (got {value})"),
                },
            )?;
            return Ok(JNI_FALSE);
        }
    };
    match state::wait_for_fence(state::as_handle(handle), value, timeout_ns) {
        Ok(true) => Ok(JNI_TRUE),
        Ok(false) => Ok(JNI_FALSE),
        Err(error) => {
            fail(env, error)?;
            Ok(JNI_FALSE)
        }
    }
}

/// `dx12CopyBuffer`.
pub(crate) fn copy_buffer(
    env: &mut Env<'_>,
    handle: jlong,
    source: jlong,
    source_offset: jlong,
    destination: jlong,
    destination_offset: jlong,
    size: jlong,
) -> JniResult<()> {
    let result = state::copy_buffer(
        state::as_handle(handle),
        state::as_handle(source),
        source_offset,
        state::as_handle(destination),
        destination_offset,
        size,
    );
    match result {
        Ok(()) => Ok(()),
        Err(error) => {
            fail(env, error)?;
            Ok(())
        }
    }
}

/// `dx12WriteToTexture`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn write_to_texture(
    env: &mut Env<'_>,
    handle: jlong,
    staging: jlong,
    staging_offset: jlong,
    width: jint,
    height: jint,
    texture: jlong,
    mip: jint,
    layer: jint,
    destination_x: jint,
    destination_y: jint,
) -> JniResult<()> {
    let result = state::write_to_texture(
        state::as_handle(handle),
        state::as_handle(staging),
        staging_offset,
        width,
        height,
        state::as_handle(texture),
        mip,
        layer,
        destination_x,
        destination_y,
    );
    match result {
        Ok(()) => Ok(()),
        Err(error) => {
            fail(env, error)?;
            Ok(())
        }
    }
}

/// `dx12CopyBufferToTexture`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn copy_buffer_to_texture(
    env: &mut Env<'_>,
    handle: jlong,
    source: jlong,
    source_offset: jlong,
    source_width: jint,
    source_height: jint,
    texture: jlong,
    mip: jint,
    layer: jint,
    destination_x: jint,
    destination_y: jint,
    width: jint,
    height: jint,
) -> JniResult<()> {
    let result = state::copy_buffer_to_texture(
        state::as_handle(handle),
        state::as_handle(source),
        source_offset,
        source_width,
        source_height,
        state::as_handle(texture),
        mip,
        layer,
        destination_x,
        destination_y,
        width,
        height,
    );
    match result {
        Ok(()) => Ok(()),
        Err(error) => {
            fail(env, error)?;
            Ok(())
        }
    }
}

/// `dx12CopyTextureToBuffer`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn copy_texture_to_buffer(
    env: &mut Env<'_>,
    handle: jlong,
    texture: jlong,
    mip: jint,
    layer: jint,
    source_x: jint,
    source_y: jint,
    width: jint,
    height: jint,
    destination: jlong,
    destination_offset: jlong,
) -> JniResult<()> {
    let result = state::copy_texture_to_buffer(
        state::as_handle(handle),
        state::as_handle(texture),
        mip,
        layer,
        source_x,
        source_y,
        width,
        height,
        state::as_handle(destination),
        destination_offset,
    );
    match result {
        Ok(()) => Ok(()),
        Err(error) => {
            fail(env, error)?;
            Ok(())
        }
    }
}

/// `dx12CopyTextureToTexture`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn copy_texture_to_texture(
    env: &mut Env<'_>,
    handle: jlong,
    source: jlong,
    destination: jlong,
    mip: jint,
    layer: jint,
    source_x: jint,
    source_y: jint,
    destination_x: jint,
    destination_y: jint,
    width: jint,
    height: jint,
) -> JniResult<()> {
    let result = state::copy_texture_to_texture(
        state::as_handle(handle),
        state::as_handle(source),
        state::as_handle(destination),
        mip,
        layer,
        source_x,
        source_y,
        destination_x,
        destination_y,
        width,
        height,
    );
    match result {
        Ok(()) => Ok(()),
        Err(error) => {
            fail(env, error)?;
            Ok(())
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

// -- surfaces ----------------------------------------------------------------

/// `dx12CreateSurface`: a real handle, or `0` with the typed failure logged.
pub(crate) fn create_surface(_env: &mut Env<'_>, hwnd: jlong) -> JniResult<jlong> {
    let hwnd = u64::try_from(hwnd).unwrap_or(0);
    match state::create_surface(hwnd) {
        Ok(handle) => Ok(handle as jlong),
        Err(error) => {
            report(error);
            Ok(0)
        }
    }
}

/// `dx12SurfacePresentModes`: `int[]` of the Java ordinals the surface advertises.
pub(crate) fn surface_present_modes(env: &mut Env<'_>) -> JniResult<jintArray> {
    let values = state::surface_present_modes();
    let array = JIntArray::new(env, values.len())?;
    array.set_region(env, 0, &values)?;
    Ok(array.into_raw())
}

/// `dx12ConfigureSurface`: every oracle success path is Java's `true`.
pub(crate) fn configure_surface(
    _env: &mut Env<'_>,
    surface: jlong,
    width: jint,
    height: jint,
    present_mode: jint,
) -> JniResult<jboolean> {
    match state::configure_surface(state::as_handle(surface), width, height, present_mode) {
        Ok(()) => Ok(JNI_TRUE),
        Err(error) => {
            report(error);
            Ok(JNI_FALSE)
        }
    }
}

/// `dx12AcquireSurface`.
pub(crate) fn acquire_surface(_env: &mut Env<'_>, surface: jlong) -> JniResult<jboolean> {
    match state::acquire_surface(state::as_handle(surface)) {
        Ok(()) => Ok(JNI_TRUE),
        Err(error) => {
            report(error);
            Ok(JNI_FALSE)
        }
    }
}

/// `dx12BlitSurface`: records into the encoder's open list; a failure is logged, never thrown
/// (the oracle's `blitSurface` returned `void` and only printed the error).
pub(crate) fn blit_surface(
    _env: &mut Env<'_>,
    ctx: jlong,
    surface: jlong,
    texture: jlong,
) -> JniResult<()> {
    if let Err(error) = state::blit_surface(
        state::as_handle(ctx),
        state::as_handle(surface),
        state::as_handle(texture),
    ) {
        report(error);
    }
    Ok(())
}

/// `dx12PresentSurface`: the vsync decision comes from the configured present mode.
pub(crate) fn present_surface(_env: &mut Env<'_>, surface: jlong) -> JniResult<()> {
    if let Err(error) = state::present_surface(state::as_handle(surface)) {
        report(error);
    }
    Ok(())
}

/// `dx12DestroySurface`: best-effort, never throws (Java `close()` path).
pub(crate) fn destroy_surface(surface: jlong) {
    state::destroy_surface(state::as_handle(surface));
}

/// `dx12GetBackBufferHandle`: the acquired back buffer's raw COM pointer, `0` when none.
pub(crate) fn back_buffer_handle(_env: &mut Env<'_>, surface: jlong) -> JniResult<jlong> {
    match state::surface_back_buffer_handle(state::as_handle(surface)) {
        Ok(raw) => Ok(raw as jlong),
        Err(error) => {
            report(error);
            Ok(0)
        }
    }
}

/// `dx12IsSurfaceSuboptimal`.
pub(crate) fn is_surface_suboptimal(_env: &mut Env<'_>, surface: jlong) -> JniResult<jboolean> {
    match state::surface_is_suboptimal(state::as_handle(surface)) {
        Ok(true) => Ok(JNI_TRUE),
        Ok(false) => Ok(JNI_FALSE),
        Err(error) => {
            report(error);
            Ok(JNI_FALSE)
        }
    }
}

/// `dx12GetActiveSurfaceHandle`: `0` before a successful configure or after destroy.
pub(crate) fn active_surface_handle() -> jlong {
    state::active_surface_handle() as jlong
}

/// `dx12ReadbackSurfacePixels`: `int[36]`, or `null` with the failure logged (the oracle's
/// `jni_bridge_p5.cpp:554-693` returned `nullptr` for every failure path).
pub(crate) fn readback_surface_pixels(env: &mut Env<'_>, surface: jlong) -> JniResult<jintArray> {
    let pixels = match state::readback_surface_pixels(state::as_handle(surface)) {
        Ok(pixels) => pixels,
        Err(error) => {
            report(error);
            return Ok(std::ptr::null_mut());
        }
    };
    let array = JIntArray::new(env, pixels.len())?;
    array.set_region(env, 0, &pixels)?;
    Ok(array.into_raw())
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
