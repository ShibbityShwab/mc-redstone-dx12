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
use jni::objects::{JByteArray, JByteBuffer, JFloatArray, JIntArray, JLongArray, JObject, JString};
use jni::strings::JNIString;
use jni::sys::{
    JNI_FALSE, JNI_TRUE, jarray, jboolean, jbyte, jbyteArray, jdouble, jfloat, jfloatArray, jint,
    jintArray, jlong, jlongArray, jobject, jstring,
};
use jni::{JValue, jni_sig, jni_str};

use redstone_rt::scene::{RtKey, SectionUpload};

use std::cell::RefCell;

use crate::state::{self, BridgeError, ColorPassRequest, DepthPassRequest, PushBindingRequest};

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

/// `dx12GetFsr4Status`: the runtime's one-line status, non-null in every state.
pub(crate) fn fsr4_status(env: &mut Env<'_>) -> JniResult<jstring> {
    Ok(env.new_string(state::fsr4_status())?.into_raw())
}

/// `dx12GetHdrStatus`: the HDR10 mode/display/paper-white line, non-null in every state.
pub(crate) fn hdr_status(env: &mut Env<'_>) -> JniResult<jstring> {
    Ok(env.new_string(state::hdr_status_text())?.into_raw())
}

/// `dx12EnumerateAdapters`: adapter-list JSON, non-null even before device creation.
pub(crate) fn enumerate_adapters(env: &mut Env<'_>) -> JniResult<jstring> {
    Ok(env.new_string(state::adapters_json())?.into_raw())
}

/// `dx12RtDenoiseStatus`: Ray Regeneration's one-line status, non-null in every state.
pub(crate) fn rt_denoise_status(env: &mut Env<'_>) -> JniResult<jstring> {
    Ok(env.new_string(state::rt_denoise_status())?.into_raw())
}

/// `dx12NrcStatus`: Radiance Caching's one-line status, non-null in every state and never a false
/// "ready" (the frame path is explicitly deferred; see `renderer/docs/FFX.md` §9.4).
pub(crate) fn nrc_status(env: &mut Env<'_>) -> JniResult<jstring> {
    Ok(env.new_string(state::nrc_status())?.into_raw())
}

/// `dx12NrcFrame`: read the shared 86-float camera block and record one NRC frame.
#[allow(clippy::too_many_arguments)]
pub(crate) fn nrc_frame(
    env: &mut Env<'_>,
    ctx: jlong,
    depth_view: jlong,
    prediction: jlong,
    composite: jlong,
    scene_color: jlong,
    camera: jfloatArray,
    width: jint,
    height: jint,
) -> JniResult<jboolean> {
    if camera.is_null() {
        report(BridgeError::Argument {
            message: "dx12NrcFrame: null camera block".to_owned(),
        });
        return Ok(JNI_FALSE);
    }
    // SAFETY: `camera` is this export's live local reference for the call.
    let array = unsafe { JFloatArray::from_raw(env, camera) };
    let mut values = [0.0f32; 86];
    if array.get_region(env, 0, &mut values).is_err() {
        report(BridgeError::Argument {
            message: "dx12NrcFrame: camera block shorter than 86 floats".to_owned(),
        });
        return Ok(JNI_FALSE);
    }
    Ok(
        if state::nrc_frame(
            state::as_handle(ctx),
            state::as_handle(depth_view),
            state::as_handle(prediction),
            state::as_handle(composite),
            state::as_handle(scene_color),
            &values,
            width,
            height,
        ) {
            JNI_TRUE
        } else {
            JNI_FALSE
        },
    )
}

/// `dx12NrcDiag`: non-blocking 33-float diagnostics, `null` before the first readback.
pub(crate) fn nrc_diag(env: &mut Env<'_>) -> JniResult<jfloatArray> {
    match state::nrc_diag() {
        Some(values) => {
            let array = env.new_float_array(values.len())?;
            array.set_region(env, 0, &values)?;
            Ok(array.into_raw())
        }
        None => Ok(std::ptr::null_mut()),
    }
}

/// `dx12RtDenoiseSmokeTest`: run the offscreen synthetic denoiser probe (blocking; evidence line
/// in `dll-diag.log`). Returns the PASS/WEAK/FAIL summary, never a Java exception.
pub(crate) fn rt_denoise_smoke_test(env: &mut Env<'_>) -> JniResult<jstring> {
    let line = state::rt_denoise_smoke_test();
    redstone_diag::evidence(&line);
    Ok(env.new_string(line)?.into_raw())
}

/// `dx12RtDenoiseDispatch`: read the 86-float camera block and run one live frame.
pub(crate) fn rt_denoise_dispatch(
    env: &mut Env<'_>,
    ctx: jlong,
    visibility: jlong,
    output: jlong,
    camera: jfloatArray,
    width: jint,
    height: jint,
) -> JniResult<jboolean> {
    let values = match read_floats(env, camera, "dx12RtDenoiseDispatch camera") {
        Ok(values) => values,
        Err(message) => {
            report(BridgeError::Argument { message });
            return Ok(JNI_FALSE);
        }
    };
    Ok(
        if state::rt_denoise_dispatch(
            state::as_handle(ctx),
            state::as_handle(visibility),
            state::as_handle(output),
            &values,
            width,
            height,
        ) {
            JNI_TRUE
        } else {
            JNI_FALSE
        },
    )
}

/// `dx12RtDenoiseRadianceDispatch`: the radiance-mode (RTGI pair) live frame.
#[allow(clippy::too_many_arguments)]
pub(crate) fn rt_denoise_radiance_dispatch(
    env: &mut Env<'_>,
    ctx: jlong,
    visibility: jlong,
    radiance: jlong,
    reference: jlong,
    output: jlong,
    camera: jfloatArray,
    width: jint,
    height: jint,
) -> JniResult<jboolean> {
    let values = match read_floats(env, camera, "dx12RtDenoiseRadianceDispatch camera") {
        Ok(values) => values,
        Err(message) => {
            report(BridgeError::Argument { message });
            return Ok(JNI_FALSE);
        }
    };
    Ok(
        if state::rt_denoise_radiance_dispatch(
            state::as_handle(ctx),
            state::as_handle(visibility),
            state::as_handle(radiance),
            state::as_handle(reference),
            state::as_handle(output),
            &values,
            width,
            height,
        ) {
            JNI_TRUE
        } else {
            JNI_FALSE
        },
    )
}

/// `dx12RtDenoiseRadianceStats`: blocking radiance-ring readback summary.
pub(crate) fn rt_denoise_radiance_stats(env: &mut Env<'_>) -> JniResult<jstring> {
    let line = state::rt_denoise_radiance_stats();
    redstone_diag::evidence(&line);
    Ok(env.new_string(line)?.into_raw())
}

/// `dx12GetAmdFgStatus`: the one-line FG status (never throws, never empty).
pub(crate) fn amd_fg_status(env: &mut Env<'_>) -> JniResult<jstring> {
    Ok(env.new_string(state::amd_fg_status())?.into_raw())
}

/// `dx12DlssCaptureFrame`: read the 98-float camera block and run the shared capture pass.
pub(crate) fn dlss_capture_frame(
    env: &mut Env<'_>,
    ctx: jlong,
    surface: jlong,
    depth: jlong,
    data: jfloatArray,
) -> JniResult<jboolean> {
    let values = match read_floats(env, data, "dx12DlssCaptureFrame data") {
        Ok(values) => values,
        Err(message) => {
            report(BridgeError::Argument { message });
            return Ok(JNI_FALSE);
        }
    };
    Ok(
        if state::dlss_capture_frame(
            state::as_handle(ctx),
            state::as_handle(surface),
            state::as_handle(depth),
            &values,
        ) {
            JNI_TRUE
        } else {
            JNI_FALSE
        },
    )
}

/// `dx12GetTimestampNow`: the documented W3 tombstone value (`0`), never an exception.
///
/// The oracle ran a temporary query heap + one-shot submission here. That is a debug-path GPU
/// submission the bridge intentionally does not reproduce until W2 owns a query API; the only
/// consumer (`Dx12Device.getTimestampCalibrationOffset`) then computes `gpuNanos = 0`.
pub(crate) fn timestamp_now() -> jlong {
    state::timestamp_now() as jlong
}

// -- timestamp query pools ---------------------------------------------------

/// `dx12CreateQueryPool`: a non-zero registry handle for a positive size.
///
/// A real D3D12 timestamp heap is used when the session can create one; otherwise the export
/// returns a CPU tombstone handle (writes are counted, reads return `0`). A non-positive size is
/// a Java bug and throws `IllegalStateException`, exactly like the oracle's
/// `createQueryPool: size must be positive` path.
pub(crate) fn create_query_pool(env: &mut Env<'_>, size: jint) -> JniResult<jlong> {
    match state::create_query_pool(size) {
        Ok(handle) => Ok(handle as jlong),
        Err(error) => {
            fail(env, error)?;
            Ok(0)
        }
    }
}

/// `dx12DestroyQueryPool`: best-effort, never throws (Java `close()` path).
pub(crate) fn destroy_query_pool(pool: jlong) {
    state::destroy_query_pool(state::as_handle(pool));
}

/// `dx12WriteTimestamp`: real `EndQuery` or a tombstone counter; malformed arguments throw.
pub(crate) fn write_timestamp(
    env: &mut Env<'_>,
    ctx: jlong,
    pool: jlong,
    index: jint,
) -> JniResult<()> {
    match state::write_timestamp(state::as_handle(ctx), state::as_handle(pool), index) {
        Ok(()) => Ok(()),
        Err(error) => {
            fail(env, error)?;
            Ok(())
        }
    }
}

/// `dx12ReadQueryValue`: one timestamp, `0` for a tombstone or a failed readback.
pub(crate) fn read_query_value(env: &mut Env<'_>, pool: jlong, index: jint) -> JniResult<jlong> {
    match state::read_query_value(state::as_handle(pool), index) {
        Ok(value) => Ok(value as jlong),
        Err(error) => {
            fail(env, error)?;
            Ok(0)
        }
    }
}

/// `dx12ReadQueryValues`: fill the caller's `long[]` with the resolved range.
///
/// `count` is authoritative (the ABI's array rule): the array must have at least `count` slots,
/// but may be longer because Java reuses scratch allocations. A zero count is a no-op even when
/// `out` is null (`new long[0]` is a legal Java array, and `getValues(i, 0)` reaches here).
pub(crate) fn read_query_values(
    env: &mut Env<'_>,
    pool: jlong,
    start: jint,
    count: jint,
    out: jlongArray,
) -> JniResult<()> {
    let values = match state::read_query_values(state::as_handle(pool), start, count) {
        Ok(values) => values,
        Err(error) => {
            fail(env, error)?;
            return Ok(());
        }
    };
    if values.is_empty() {
        return Ok(());
    }
    if out.is_null() {
        fail(
            env,
            BridgeError::Argument {
                message: "dx12ReadQueryValues: out array is null".to_owned(),
            },
        )?;
        return Ok(());
    }
    // SAFETY: `out` is this export's array argument, a live local reference for the call; no
    // other wrapper owns it.
    let array = unsafe { JLongArray::from_raw(env, out) };
    let length = match array.len(env) {
        Ok(length) => length,
        Err(error) => {
            fail(
                env,
                BridgeError::Argument {
                    message: format!(
                        "dx12ReadQueryValues: out array length is unreadable ({error})"
                    ),
                },
            )?;
            return Ok(());
        }
    };
    if length < values.len() {
        fail(
            env,
            BridgeError::Argument {
                message: format!(
                    "dx12ReadQueryValues: out array has {length} slot(s) but count is {}",
                    values.len()
                ),
            },
        )?;
        return Ok(());
    }
    array.set_region(env, 0, &values)?;
    Ok(())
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

// -- compute pipelines (P69: LOD / shader-pack GPU compute) ------------------

/// `dx12CreateComputePipeline`: compile/build and return a real handle, or `0` with a logged
/// reason.
///
/// The Java contract (`Dx12LodRenderer.ensureCompute`, `Dx12ShaderPackRenderer`) treats `0` as
/// "fall back to CPU / skip this pass", so every failure here is a log + `0`, never a throw:
/// a shader-pack source is user content and a compile failure must not abort the frame.
pub(crate) fn create_compute_pipeline(
    env: &mut Env<'_>,
    cs: jbyteArray,
    srv_count: jint,
    uav_count: jint,
    const_count: jint,
) -> JniResult<jlong> {
    let source = match read_bytes(env, cs, "dx12CreateComputePipeline cs") {
        Ok(bytes) => bytes
            .into_iter()
            .map(|byte| byte as u8)
            .collect::<Vec<u8>>(),
        Err(message) => {
            redstone_diag::log(
                redstone_diag::Level::Error,
                format!(
                    "[dx12-native] dx12CreateComputePipeline failed: {message} (returns 0; the \
                     Java frontend falls back to CPU mesh generation / skips the compute pass)"
                ),
            );
            return Ok(0);
        }
    };
    match state::create_compute_pipeline(&source, srv_count, uav_count, const_count) {
        Ok(handle) => Ok(handle as jlong),
        Err(error) => {
            report(error);
            Ok(0)
        }
    }
}

/// `dx12DestroyComputePipeline`: best-effort, never throws (the Java `close()` path).
pub(crate) fn destroy_compute_pipeline(pipeline: jlong) {
    state::destroy_compute_pipeline(state::as_handle(pipeline));
}

/// Read one class of `dx12DispatchCompute` packed bindings.
///
/// The four arrays are parallel; `buffers` is authoritative for the count, exactly like the
/// frozen `readBindings` (`jni_bridge_p69.cpp:34-58`). A mismatch is a Java packing bug and
/// becomes a dispatch diagnostic string, never an exception.
fn read_compute_bindings(
    env: &Env<'_>,
    buffers: jlongArray,
    offsets: jintArray,
    counts: jintArray,
    strides: jintArray,
    what: &str,
) -> Result<Vec<state::ComputeDispatchBinding>, String> {
    let buffers = read_longs(env, buffers, what)?;
    let offsets = read_ints(env, offsets, what)?;
    let counts = read_ints(env, counts, what)?;
    let strides = read_ints(env, strides, what)?;
    for (name, len) in [
        ("offsets", offsets.len()),
        ("counts", counts.len()),
        ("strides", strides.len()),
    ] {
        if len != buffers.len() {
            return Err(format!(
                "{what}: parallel array {name} has {len} entry/entries but the buffer array has {}",
                buffers.len()
            ));
        }
    }
    let mut bindings = Vec::with_capacity(buffers.len());
    for (index, buffer) in buffers.iter().enumerate() {
        bindings.push(state::ComputeDispatchBinding {
            buffer: state::as_handle(*buffer),
            offset: offsets[index],
            count: counts[index],
            stride: strides[index],
        });
    }
    Ok(bindings)
}

/// `dx12DispatchCompute`: `null` on success, a diagnostic `String` on failure.
///
/// The Java callers chain the string (`Dx12LodRenderer` permanently falls back to CPU;
/// `Dx12ShaderPackRenderer` aborts the frame's pass chain), so failures never throw.
#[allow(clippy::too_many_arguments)]
pub(crate) fn dispatch_compute(
    env: &mut Env<'_>,
    ctx: jlong,
    pipeline: jlong,
    constants: jintArray,
    srv_buffers: jlongArray,
    srv_offsets: jintArray,
    srv_counts: jintArray,
    srv_strides: jintArray,
    uav_buffers: jlongArray,
    uav_offsets: jintArray,
    uav_counts: jintArray,
    uav_strides: jintArray,
    group_x: jint,
    group_y: jint,
    group_z: jint,
) -> JniResult<jstring> {
    let result = (|| {
        let constants = read_ints(env, constants, "dx12DispatchCompute constants")?;
        let srvs = read_compute_bindings(
            env,
            srv_buffers,
            srv_offsets,
            srv_counts,
            srv_strides,
            "dx12DispatchCompute srv",
        )?;
        let uavs = read_compute_bindings(
            env,
            uav_buffers,
            uav_offsets,
            uav_counts,
            uav_strides,
            "dx12DispatchCompute uav",
        )?;
        Ok::<_, String>((constants, srvs, uavs))
    })();
    let (constants, srvs, uavs) = match result {
        Ok(parts) => parts,
        Err(reason) => {
            let message = format!("dx12DispatchCompute: {reason}");
            redstone_diag::log(
                redstone_diag::Level::Warn,
                format!("[dx12-native] {message}"),
            );
            return Ok(env.new_string(message)?.into_raw());
        }
    };
    match state::dispatch_compute(
        state::as_handle(ctx),
        state::as_handle(pipeline),
        &constants,
        &srvs,
        &uavs,
        [group_x, group_y, group_z],
    ) {
        Ok(()) => Ok(std::ptr::null_mut()),
        Err(reason) => {
            let message = format!("dx12DispatchCompute: {reason}");
            Ok(env.new_string(message)?.into_raw())
        }
    }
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

// -- render passes and draws -------------------------------------------------

// ---------------------------------------------------------------------------
// P33 parallel bundle path (W6): array/callback marshalling
// ---------------------------------------------------------------------------

fn log_async_reject(what: &str, message: impl std::fmt::Display) {
    redstone_diag::log(
        redstone_diag::Level::Error,
        format!(
            "[dx12-native] {what} failed: {message} (returns false; the caller falls back to \
                 serial recording)"
        ),
    );
}

/// Read one `long[]` argument or return `None` after logging.
fn async_longs(env: &Env<'_>, raw: jlongArray, what: &str) -> Option<Vec<i64>> {
    match read_longs(env, raw, what) {
        Ok(values) => Some(values),
        Err(message) => {
            log_async_reject(what, message);
            None
        }
    }
}

/// Read one `int[]` argument or return `None` after logging.
fn async_ints(env: &Env<'_>, raw: jintArray, what: &str) -> Option<Vec<i32>> {
    match read_ints(env, raw, what) {
        Ok(values) => Some(values),
        Err(message) => {
            log_async_reject(what, message);
            None
        }
    }
}

/// `dx12AsyncBundleRecordPartition` / `dx12AsyncBundleRecordPartitionShared`.
///
/// The ABI passes 14 parallel arrays; the bridge reads them into owned vectors once and hands the
/// recorder a typed view. A short array is the export's `false` (the caller re-records the batch
/// serially), never a Rust panic.
#[allow(clippy::too_many_arguments)]
pub(crate) fn async_bundle_record_partition(
    env: &mut Env<'_>,
    alloc: jlong,
    pool: jlong,
    worker: jint,
    base_slot: jint,
    bc: jint,
    start_draw: jint,
    count: jint,
    binding_type: jintArray,
    binding_buffer: jlongArray,
    binding_offset: jlongArray,
    binding_length: jlongArray,
    binding_view: jlongArray,
    index_buffer: jlongArray,
    index_type: jintArray,
    index_count: jintArray,
    first_index: jintArray,
    base_vertex: jintArray,
    vertex_slot: jintArray,
    vertex_buffer: jlongArray,
    vertex_offset: jlongArray,
    vertex_stride: jintArray,
    shared: bool,
) -> JniResult<jboolean> {
    let what = if shared {
        "dx12AsyncBundleRecordPartitionShared"
    } else {
        "dx12AsyncBundleRecordPartition"
    };
    let Some(binding_type) = async_ints(env, binding_type, what) else {
        return Ok(JNI_FALSE);
    };
    let Some(binding_buffer) = async_longs(env, binding_buffer, what) else {
        return Ok(JNI_FALSE);
    };
    let Some(binding_offset) = async_longs(env, binding_offset, what) else {
        return Ok(JNI_FALSE);
    };
    let Some(binding_length) = async_longs(env, binding_length, what) else {
        return Ok(JNI_FALSE);
    };
    let Some(binding_view) = async_longs(env, binding_view, what) else {
        return Ok(JNI_FALSE);
    };
    let Some(index_buffer) = async_longs(env, index_buffer, what) else {
        return Ok(JNI_FALSE);
    };
    let Some(index_type) = async_ints(env, index_type, what) else {
        return Ok(JNI_FALSE);
    };
    let Some(index_count) = async_ints(env, index_count, what) else {
        return Ok(JNI_FALSE);
    };
    let Some(first_index) = async_ints(env, first_index, what) else {
        return Ok(JNI_FALSE);
    };
    let Some(base_vertex) = async_ints(env, base_vertex, what) else {
        return Ok(JNI_FALSE);
    };
    let Some(vertex_slot) = async_ints(env, vertex_slot, what) else {
        return Ok(JNI_FALSE);
    };
    let Some(vertex_buffer) = async_longs(env, vertex_buffer, what) else {
        return Ok(JNI_FALSE);
    };
    let Some(vertex_offset) = async_longs(env, vertex_offset, what) else {
        return Ok(JNI_FALSE);
    };
    let Some(vertex_stride) = async_ints(env, vertex_stride, what) else {
        return Ok(JNI_FALSE);
    };
    let arrays = crate::async_parallel::RecordPartition {
        base_slot,
        bindings_per_draw: bc,
        start_draw,
        count,
        binding_type: &binding_type,
        binding_buffer: &binding_buffer,
        binding_offset: &binding_offset,
        binding_length: &binding_length,
        binding_view: &binding_view,
        index_buffer: &index_buffer,
        index_type: &index_type,
        index_count: &index_count,
        first_index: &first_index,
        base_vertex: &base_vertex,
        vertex_slot: &vertex_slot,
        vertex_buffer: &vertex_buffer,
        vertex_offset: &vertex_offset,
        vertex_stride: &vertex_stride,
        shared,
    };
    Ok(
        if crate::async_parallel::bundle_record_partition(alloc as u64, pool as u64, worker, arrays)
        {
            JNI_TRUE
        } else {
            JNI_FALSE
        },
    )
}

/// `dx12AsyncPrepareCBVBuffers` / `dx12AsyncPrepareIndexBuffers` / `dx12AsyncPrepareTextureViews`.
pub(crate) fn async_prepare_handles(
    env: &mut Env<'_>,
    ctx: jlong,
    handles: jlongArray,
    what: &'static str,
    route: PrepareRoute,
) -> JniResult<jboolean> {
    let Some(handles) = async_longs(env, handles, what) else {
        return Ok(JNI_FALSE);
    };
    let ok = match route {
        PrepareRoute::Cbv => crate::async_parallel::prepare_buffers(ctx as u64, &handles, false),
        PrepareRoute::Index => crate::async_parallel::prepare_buffers(ctx as u64, &handles, true),
        PrepareRoute::TextureViews => {
            crate::async_parallel::prepare_texture_views(ctx as u64, &handles)
        }
    };
    Ok(if ok { JNI_TRUE } else { JNI_FALSE })
}

/// Which prepare export is being served.
#[derive(Debug, Clone, Copy)]
pub(crate) enum PrepareRoute {
    /// `dx12AsyncPrepareCBVBuffers` (also covers vertex buffers).
    Cbv,
    /// `dx12AsyncPrepareIndexBuffers`.
    Index,
    /// `dx12AsyncPrepareTextureViews`.
    TextureViews,
}

/// `dx12AsyncFenceRegisterCallback`: wrap the Java `Dx12FenceCallback` in a global reference and
/// hand the fence manager a closure that attaches to the JVM on the monitor thread.
pub(crate) fn async_fence_register_callback(
    env: &mut Env<'_>,
    manager: jlong,
    value: jlong,
    callback: jobject,
    timeout_ms: jlong,
) -> JniResult<jboolean> {
    const WHAT: &str = "dx12AsyncFenceRegisterCallback";
    if callback.is_null() {
        log_async_reject(WHAT, "callback is null");
        return Ok(JNI_FALSE);
    }
    let vm = match env.get_java_vm() {
        Ok(vm) => vm,
        Err(error) => {
            log_async_reject(WHAT, format!("GetJavaVM: {error}"));
            return Ok(JNI_FALSE);
        }
    };
    // SAFETY: `callback` is this export's `jobject` argument, a live local reference for the call;
    // `new_global_ref` makes it usable from the monitor thread.
    let global = match env.new_global_ref(unsafe { JObject::from_raw(env, callback) }) {
        Ok(global) => global,
        Err(error) => {
            log_async_reject(WHAT, format!("NewGlobalRef: {error}"));
            return Ok(JNI_FALSE);
        }
    };
    let callback: redstone_gpu::FenceCallback = Box::new(move |fence_value, success| {
        let result = vm.attach_current_thread(|env| -> jni::errors::Result<()> {
            env.call_method(
                &global,
                jni_str!("onFenceComplete"),
                jni_sig!("(JZ)V"),
                &[JValue::Long(fence_value as i64), JValue::Bool(success)],
            )?;
            Ok(())
        });
        if let Err(error) = result {
            redstone_diag::log(
                redstone_diag::Level::Warn,
                format!(
                    "[dx12-native] {WHAT}: onFenceComplete({fence_value}, {success}) failed: \
                     {error}"
                ),
            );
        }
    });
    let accepted = crate::async_parallel::fence_register_callback(
        manager as u64,
        value as u64,
        timeout_ms,
        callback,
    );
    Ok(if accepted { JNI_TRUE } else { JNI_FALSE })
}

/// Read a `jlongArray` into owned values; a `null` array reads as empty.
///
/// The ABI's optional parallel arrays (`clearColors`, `colorMips`, …) may be absent — Java passes
/// `null` for `clearColors` on the RT-shadow composite pass — so `null`/empty means "defaults".
fn read_longs(env: &Env<'_>, raw: jlongArray, what: &str) -> Result<Vec<i64>, String> {
    if raw.is_null() {
        return Ok(Vec::new());
    }
    // SAFETY: `raw` is this export's array argument, a live local reference for the duration of
    // the call; no other wrapper owns it.
    let array = unsafe { JLongArray::from_raw(env, raw) };
    let len = array
        .len(env)
        .map_err(|error| format!("{what}: array length is unreadable ({error})"))?;
    let mut values = vec![0i64; len];
    array
        .get_region(env, 0, &mut values)
        .map_err(|error| format!("{what}: array read failed ({error})"))?;
    Ok(values)
}

/// Read a `jintArray` into owned values; a `null` array reads as empty.
fn read_ints(env: &Env<'_>, raw: jintArray, what: &str) -> Result<Vec<i32>, String> {
    if raw.is_null() {
        return Ok(Vec::new());
    }
    // SAFETY: as in `read_longs`.
    let array = unsafe { JIntArray::from_raw(env, raw) };
    let len = array
        .len(env)
        .map_err(|error| format!("{what}: array length is unreadable ({error})"))?;
    let mut values = vec![0i32; len];
    array
        .get_region(env, 0, &mut values)
        .map_err(|error| format!("{what}: array read failed ({error})"))?;
    Ok(values)
}

/// Read a `jbyteArray` into owned values; a `null` array reads as empty.
fn read_bytes(env: &Env<'_>, raw: jbyteArray, what: &str) -> Result<Vec<i8>, String> {
    if raw.is_null() {
        return Ok(Vec::new());
    }
    // SAFETY: as in `read_longs`.
    let array = unsafe { JByteArray::from_raw(env, raw) };
    let len = array
        .len(env)
        .map_err(|error| format!("{what}: array length is unreadable ({error})"))?;
    let mut values = vec![0i8; len];
    array
        .get_region(env, 0, &mut values)
        .map_err(|error| format!("{what}: array read failed ({error})"))?;
    Ok(values)
}

/// Read a `jfloatArray` into owned values; a `null` array reads as empty.
fn read_floats(env: &Env<'_>, raw: jfloatArray, what: &str) -> Result<Vec<f32>, String> {
    if raw.is_null() {
        return Ok(Vec::new());
    }
    // SAFETY: as in `read_longs`.
    let array = unsafe { JFloatArray::from_raw(env, raw) };
    let len = array
        .len(env)
        .map_err(|error| format!("{what}: array length is unreadable ({error})"))?;
    let mut values = vec![0f32; len];
    array
        .get_region(env, 0, &mut values)
        .map_err(|error| format!("{what}: array read failed ({error})"))?;
    Ok(values)
}

/// Pick `values[index]` from an optional parallel array, or `default` when the array is absent.
fn optional_at<T: Copy>(values: &[T], index: usize, default: T, what: &str) -> Result<T, String> {
    match values.get(index) {
        Some(value) => Ok(*value),
        None if values.is_empty() => Ok(default),
        None => Err(format!(
            "{what}: the parallel array has {} entry/entries but index {index} is requested",
            values.len()
        )),
    }
}

/// The three values a `dx12BeginRenderPass` call decodes into.
type BeginRenderPassRequest = (Vec<ColorPassRequest>, Option<DepthPassRequest>, [i32; 4]);

/// Flatten `dx12BeginRenderPass`'s parallel arrays into the state layer's requests.
#[allow(clippy::too_many_arguments)]
fn build_begin_render_pass(
    env: &Env<'_>,
    color_textures: jlongArray,
    color_mips: jintArray,
    color_clear_flags: jbyteArray,
    clear_colors: jfloatArray,
    depth_texture: jlong,
    depth_mip: jint,
    depth_clear_flag: jbyte,
    depth_clear_value: jdouble,
    area: [i32; 4],
) -> Result<BeginRenderPassRequest, String> {
    const EXPORT: &str = "dx12BeginRenderPass";
    let textures = read_longs(env, color_textures, EXPORT)?;
    let mips = read_ints(env, color_mips, EXPORT)?;
    let flags = read_bytes(env, color_clear_flags, EXPORT)?;
    let colors = read_floats(env, clear_colors, EXPORT)?;

    let mut requests = Vec::with_capacity(textures.len());
    for (index, raw) in textures.iter().enumerate() {
        let mip = optional_at(&mips, index, 0, "dx12BeginRenderPass colorMips")?;
        if mip < 0 {
            return Err(format!(
                "dx12BeginRenderPass: colorMips[{index}] must not be negative (got {mip})"
            ));
        }
        let flag = optional_at(&flags, index, 0, "dx12BeginRenderPass colorClearFlags")?;
        // The oracle dereferenced `clearColors` only when the flag was set and the array existed,
        // so a missing colour array means LOAD rather than a panic.
        let clear = if flag != 0 && !colors.is_empty() {
            let base = index * 4;
            if base + 3 >= colors.len() {
                return Err(format!(
                    "dx12BeginRenderPass: colorClearFlags[{index}] asks for a clear but \
                     clearColors has only {} float(s) (needs 4 at offset {base})",
                    colors.len()
                ));
            }
            Some([
                colors[base],
                colors[base + 1],
                colors[base + 2],
                colors[base + 3],
            ])
        } else {
            None
        };
        requests.push(ColorPassRequest {
            texture: state::as_handle(*raw),
            mip: mip as u32,
            clear,
        });
    }
    let depth = if depth_texture == 0 {
        None
    } else {
        if depth_mip < 0 {
            return Err(format!(
                "dx12BeginRenderPass: depthMip must not be negative (got {depth_mip})"
            ));
        }
        Some(DepthPassRequest {
            texture: state::as_handle(depth_texture),
            mip: depth_mip as u32,
            clear: if depth_clear_flag != 0 {
                Some(depth_clear_value as f32)
            } else {
                None
            },
        })
    };
    Ok((requests, depth, area))
}

/// `dx12BeginRenderPass`: a `void` export, so a failure is logged instead of thrown.
///
/// Java records the draws of a pass it *thinks* opened; a throw here would abort the frame before
/// the pass's own recovery path runs. The first draw of a failed pass then returns `false` and
/// `Dx12RenderPassBackend` throws exactly like the frozen DLL's `false` did.
#[allow(clippy::too_many_arguments)]
pub(crate) fn begin_render_pass(
    env: &mut Env<'_>,
    ctx: jlong,
    color_textures: jlongArray,
    color_mips: jintArray,
    color_clear_flags: jbyteArray,
    clear_colors: jfloatArray,
    depth_texture: jlong,
    depth_mip: jint,
    depth_clear_flag: jbyte,
    depth_clear_value: jdouble,
    x: jint,
    y: jint,
    w: jint,
    h: jint,
) -> JniResult<()> {
    let built = build_begin_render_pass(
        env,
        color_textures,
        color_mips,
        color_clear_flags,
        clear_colors,
        depth_texture,
        depth_mip,
        depth_clear_flag,
        depth_clear_value,
        [x, y, w, h],
    );
    let (colors, depth, area) = match built {
        Ok(parts) => parts,
        Err(message) => {
            report(BridgeError::Argument { message });
            return Ok(());
        }
    };
    if let Err(error) = state::begin_render_pass(state::as_handle(ctx), &colors, depth, area) {
        report(error);
    }
    Ok(())
}

/// `dx12EndRenderPass`: idempotent, a failure is logged (the export returns nothing).
pub(crate) fn end_render_pass(_env: &mut Env<'_>, ctx: jlong) -> JniResult<()> {
    if let Err(error) = state::end_render_pass(state::as_handle(ctx)) {
        report(error);
    }
    Ok(())
}

/// `dx12ClearColorTexture`.
pub(crate) fn clear_color_texture(
    _env: &mut Env<'_>,
    ctx: jlong,
    texture: jlong,
    color: [f32; 4],
) -> JniResult<()> {
    if let Err(error) =
        state::clear_color_texture(state::as_handle(ctx), state::as_handle(texture), color)
    {
        report(error);
    }
    Ok(())
}

/// `dx12ClearColorTextureRegion` (the GuiItemAtlas stale-slot clear).
pub(crate) fn clear_color_texture_region(
    _env: &mut Env<'_>,
    ctx: jlong,
    texture: jlong,
    color: [f32; 4],
    rect: [i32; 4],
) -> JniResult<()> {
    if let Err(error) = state::clear_color_texture_region(
        state::as_handle(ctx),
        state::as_handle(texture),
        color,
        rect,
    ) {
        report(error);
    }
    Ok(())
}

/// `dx12ClearDepthTexture`.
pub(crate) fn clear_depth_texture(
    _env: &mut Env<'_>,
    ctx: jlong,
    texture: jlong,
    depth: f64,
) -> JniResult<()> {
    if let Err(error) =
        state::clear_depth_texture(state::as_handle(ctx), state::as_handle(texture), depth)
    {
        report(error);
    }
    Ok(())
}

/// `dx12ClearDepthTextureRegion`.
pub(crate) fn clear_depth_texture_region(
    _env: &mut Env<'_>,
    ctx: jlong,
    texture: jlong,
    depth: f64,
    rect: [i32; 4],
) -> JniResult<()> {
    if let Err(error) = state::clear_depth_texture_region(
        state::as_handle(ctx),
        state::as_handle(texture),
        depth,
        rect,
    ) {
        report(error);
    }
    Ok(())
}

/// `dx12SetScissor`: `false` on a rejection (Java logs it and keeps the previous scissor).
pub(crate) fn set_scissor(
    _env: &mut Env<'_>,
    ctx: jlong,
    x: jint,
    y: jint,
    width: jint,
    height: jint,
) -> JniResult<jboolean> {
    match state::set_scissor(state::as_handle(ctx), [x, y, width, height]) {
        Ok(()) => Ok(JNI_TRUE),
        Err(error) => {
            report(error);
            Ok(JNI_FALSE)
        }
    }
}

/// `dx12SetVertexBuffer`.
pub(crate) fn set_vertex_buffer(
    _env: &mut Env<'_>,
    ctx: jlong,
    slot: jint,
    buffer: jlong,
    offset: jlong,
    stride: jint,
) -> JniResult<jboolean> {
    match state::set_vertex_buffer(
        state::as_handle(ctx),
        slot,
        state::as_handle(buffer),
        offset,
        stride,
    ) {
        Ok(()) => Ok(JNI_TRUE),
        Err(error) => {
            report(error);
            Ok(JNI_FALSE)
        }
    }
}

/// `dx12SetIndexBuffer`.
pub(crate) fn set_index_buffer(
    _env: &mut Env<'_>,
    ctx: jlong,
    buffer: jlong,
    index_type: jint,
) -> JniResult<jboolean> {
    match state::set_index_buffer(state::as_handle(ctx), state::as_handle(buffer), index_type) {
        Ok(()) => Ok(JNI_TRUE),
        Err(error) => {
            report(error);
            Ok(JNI_FALSE)
        }
    }
}

/// The per-thread scratch arrays for `dx12PushDescriptors`.
///
/// The push path runs ~1.2k times per frame and the Java side already reuses its parallel arrays;
/// allocating six `Vec`s plus the request list on every push was measurable. The buffers persist
/// across pushes (capacity is retained) and the request list is handed to the state layer as a
/// slice, never cloned.
#[derive(Default)]
struct PushScratch {
    types: Vec<i32>,
    buffers: Vec<i64>,
    offsets: Vec<i64>,
    lengths: Vec<i64>,
    texel_formats: Vec<i32>,
    views: Vec<i64>,
    requests: Vec<PushBindingRequest>,
}

thread_local! {
    static PUSH_SCRATCH: RefCell<PushScratch> = RefCell::new(PushScratch::default());
}

/// The caller-error line the frozen bridge produced for a short parallel array.
///
/// The frozen bridge checked **all six** parallel arrays before reading any of them, so a short
/// array is caller error even when the decoded binding kinds never read that array. That contract
/// is preserved; what changed is how the lengths are fetched (see [`raw_array_len`]).
fn short_array(name: &str, len: usize, count: usize) -> String {
    format!(
        "dx12PushDescriptors: parallel array {name} has {len} entry/entries but count is {count}"
    )
}

/// `GetArrayLength` through the raw `JNIEnv` function table.
///
/// The `jni` crate's safe `len()` wrapper performs an `ExceptionCheck` before *and* after every
/// table call; six arrays therefore cost eighteen table calls (~95 ns/push, measured by
/// `renderer/tools/jni-bench`). `GetArrayLength` cannot raise an exception, so one raw call per
/// array is enough to keep the oracle's all-six length contract at a fraction of that cost.
fn raw_array_len(env: &Env<'_>, array: jarray) -> usize {
    if array.is_null() {
        return 0; // the oracle's `GetArrayLength(NULL)` path reported length 0
    }
    let raw = env.get_raw();
    // SAFETY: `raw` is this export's live JNI environment (valid for the call), `array` is a live
    // local reference argument, and `GetArrayLength` is JNI 1.1 API that raises no exception.
    let functions = unsafe { *raw };
    let table = unsafe { &(*functions).v1_1 };
    let len = unsafe { (table.GetArrayLength)(raw, array) };
    usize::try_from(len).unwrap_or(0)
}

/// Read `count` entries of a `jintArray` into `out` (capacity retained across pushes).
///
/// The lengths are validated before any read (see [`build_push_requests`]); this helper keeps the
/// caller-error mapping for the pathological path (a pending exception from elsewhere) and the
/// null check.
fn read_ints_exact(
    env: &Env<'_>,
    raw: jintArray,
    count: usize,
    name: &str,
    out: &mut Vec<i32>,
) -> Result<(), String> {
    if raw.is_null() {
        return Err(short_array(name, 0, count));
    }
    // SAFETY: `raw` is this export's array argument, a live local reference for the call.
    let array = unsafe { JIntArray::from_raw(env, raw) };
    out.clear();
    out.resize(count, 0);
    match array.get_region(env, 0, &mut out[..count]) {
        Ok(()) => Ok(()),
        Err(error) => {
            let len = array.len(env).unwrap_or(0);
            if len >= count {
                Err(format!(
                    "dx12PushDescriptors: {name}: array read failed ({error})"
                ))
            } else {
                Err(short_array(name, len, count))
            }
        }
    }
}

/// Read `count` entries of a `jlongArray` into `out` (capacity retained across pushes).
fn read_longs_exact(
    env: &Env<'_>,
    raw: jlongArray,
    count: usize,
    name: &str,
    out: &mut Vec<i64>,
) -> Result<(), String> {
    if raw.is_null() {
        return Err(short_array(name, 0, count));
    }
    // SAFETY: as in `read_ints_exact`.
    let array = unsafe { JLongArray::from_raw(env, raw) };
    out.clear();
    out.resize(count, 0);
    match array.get_region(env, 0, &mut out[..count]) {
        Ok(()) => Ok(()),
        Err(error) => {
            let len = array.len(env).unwrap_or(0);
            if len >= count {
                Err(format!(
                    "dx12PushDescriptors: {name}: array read failed ({error})"
                ))
            } else {
                Err(short_array(name, len, count))
            }
        }
    }
}

/// Flatten `dx12PushDescriptors`' parallel arrays into `scratch.requests`.
///
/// `count` is authoritative: Java reuses oversized scratch arrays, so the table size is never
/// inferred from a length. **Every** parallel array is length-checked against `count` before any
/// read (the oracle's caller-error contract: a short array is rejected even when the binding kinds
/// never read it). Only the arrays the present binding kinds actually use are *copied*: a
/// CBV+texture table never reads `lengths` or `texelFormats`, which is exactly the LOD/terrain
/// shape. The checks use [`raw_array_len`] (one table call per array) instead of the `jni` safe
/// wrapper's three-call `len()`; the error text is unchanged.
#[allow(clippy::too_many_arguments)]
fn build_push_requests(
    env: &Env<'_>,
    count: jint,
    types: jintArray,
    buffers: jlongArray,
    offsets: jlongArray,
    lengths: jlongArray,
    texel_formats: jintArray,
    views: jlongArray,
    scratch: &mut PushScratch,
) -> Result<(), String> {
    if count < 0 {
        return Err(format!(
            "dx12PushDescriptors: count must not be negative (got {count})"
        ));
    }
    let count = count as usize;
    scratch.requests.clear();
    if count == 0 {
        return Ok(());
    }
    // The raw `GetArrayLength` calls below skip the `jni` crate's per-call pre-check, so keep the
    // JNI contract explicitly: never enter the table with an exception already pending.
    if env.exception_check() {
        return Err("dx12PushDescriptors: a Java exception is already pending".to_owned());
    }
    // The oracle checked every parallel array before reading any of them; keep that contract
    // verbatim (same array order, same message) with one raw `GetArrayLength` per array.
    for (name, len) in [
        ("types", raw_array_len(env, types)),
        ("buffers", raw_array_len(env, buffers)),
        ("offsets", raw_array_len(env, offsets)),
        ("lengths", raw_array_len(env, lengths)),
        ("texelFormats", raw_array_len(env, texel_formats)),
        ("views", raw_array_len(env, views)),
    ] {
        if len < count {
            return Err(short_array(name, len, count));
        }
    }
    // `types` decides which of the other five arrays are read at all, so it is the one array the
    // push always copies (the oracle copied all six every time).
    read_ints_exact(env, types, count, "types", &mut scratch.types)?;
    let mut needs_buffers = false;
    let mut needs_lengths = false;
    let mut needs_views = false;
    for (index, ordinal) in scratch.types[..count].iter().enumerate() {
        let kind = state::push_binding_kind(*ordinal).ok_or_else(|| {
            format!(
                "dx12PushDescriptors: binding {index} has type {ordinal}, expected 0 (CBV), \
                 1/3/4/7 (texture SRV), 2 (texel SRV), 5 (structured UAV) or 6 (structured SRV)",
            )
        })?;
        needs_buffers |= matches!(
            kind,
            state::PushBindingKind::ConstantBuffer
                | state::PushBindingKind::TexelBuffer
                | state::PushBindingKind::StructuredBuffer
                | state::PushBindingKind::StorageBuffer
        );
        needs_lengths |= matches!(
            kind,
            state::PushBindingKind::TexelBuffer
                | state::PushBindingKind::StructuredBuffer
                | state::PushBindingKind::StorageBuffer
        );
        needs_views |= kind == state::PushBindingKind::Texture;
    }
    if needs_buffers {
        read_longs_exact(env, buffers, count, "buffers", &mut scratch.buffers)?;
        read_longs_exact(env, offsets, count, "offsets", &mut scratch.offsets)?;
    }
    if needs_lengths {
        read_longs_exact(env, lengths, count, "lengths", &mut scratch.lengths)?;
        read_ints_exact(
            env,
            texel_formats,
            count,
            "texelFormats",
            &mut scratch.texel_formats,
        )?;
    }
    if needs_views {
        read_longs_exact(env, views, count, "views", &mut scratch.views)?;
    }
    for index in 0..count {
        // Already validated above; re-decoding avoids a per-push kinds vector.
        let Some(kind) = state::push_binding_kind(scratch.types[index]) else {
            return Err(format!(
                "dx12PushDescriptors: binding {index} has an invalid type ordinal"
            ));
        };
        let offset = if needs_buffers {
            u64::try_from(scratch.offsets[index]).map_err(|_| {
                format!(
                    "dx12PushDescriptors: binding {index} offset must not be negative (got {})",
                    scratch.offsets[index]
                )
            })?
        } else {
            0
        };
        let length = if needs_lengths {
            u64::try_from(scratch.lengths[index]).map_err(|_| {
                format!(
                    "dx12PushDescriptors: binding {index} length must not be negative (got {})",
                    scratch.lengths[index]
                )
            })?
        } else {
            0
        };
        let buffer = if needs_buffers {
            state::as_handle(scratch.buffers[index])
        } else {
            0
        };
        let view = if needs_views {
            state::as_handle(scratch.views[index])
        } else {
            0
        };
        let needs_buffer = matches!(
            kind,
            state::PushBindingKind::ConstantBuffer
                | state::PushBindingKind::TexelBuffer
                | state::PushBindingKind::StructuredBuffer
                | state::PushBindingKind::StorageBuffer
        );
        if needs_buffer && buffer == 0 {
            return Err(format!(
                "dx12PushDescriptors: binding {index} has a null buffer handle"
            ));
        }
        if kind == state::PushBindingKind::Texture && view == 0 {
            return Err(format!(
                "dx12PushDescriptors: binding {index} has a null texture view handle"
            ));
        }
        scratch.requests.push(PushBindingRequest {
            kind,
            buffer,
            offset,
            length,
            texel_format: if needs_lengths {
                scratch.texel_formats[index]
            } else {
                0
            },
            view,
        });
    }
    Ok(())
}

/// `dx12PushDescriptors`: the typed reason is thrown back (the oracle's Issue #10 fix), and the
/// export still returns `false` so both `Dx12RenderPassBackend` and `Dx12ShaderPackRenderer`
/// observe a failed push on the path they already handle.
#[allow(clippy::too_many_arguments)]
pub(crate) fn push_descriptors(
    env: &mut Env<'_>,
    ctx: jlong,
    count: jint,
    types: jintArray,
    buffers: jlongArray,
    offsets: jlongArray,
    lengths: jlongArray,
    texel_formats: jintArray,
    views: jlongArray,
) -> JniResult<jboolean> {
    let outcome = PUSH_SCRATCH.with(|cell| {
        let mut scratch = cell.borrow_mut();
        match build_push_requests(
            env,
            count,
            types,
            buffers,
            offsets,
            lengths,
            texel_formats,
            views,
            &mut scratch,
        ) {
            Ok(()) => state::push_descriptors(state::as_handle(ctx), &scratch.requests),
            Err(message) => Err(BridgeError::Argument { message }),
        }
    });
    match outcome {
        Ok(()) => Ok(JNI_TRUE),
        Err(error) => {
            fail(env, error)?;
            Ok(JNI_FALSE)
        }
    }
}

/// `dx12Draw`.
pub(crate) fn draw(
    _env: &mut Env<'_>,
    ctx: jlong,
    vertex_count: jint,
    instance_count: jint,
    first_vertex: jint,
    first_instance: jint,
) -> JniResult<jboolean> {
    match state::draw(
        state::as_handle(ctx),
        vertex_count,
        instance_count,
        first_vertex,
        first_instance,
    ) {
        Ok(()) => Ok(JNI_TRUE),
        Err(error) => {
            report(error);
            Ok(JNI_FALSE)
        }
    }
}

/// `dx12DrawIndexed`.
pub(crate) fn draw_indexed(
    _env: &mut Env<'_>,
    ctx: jlong,
    index_count: jint,
    instance_count: jint,
    first_index: jint,
    base_vertex: jint,
    first_instance: jint,
) -> JniResult<jboolean> {
    match state::draw_indexed(
        state::as_handle(ctx),
        index_count,
        instance_count,
        first_index,
        base_vertex,
        first_instance,
    ) {
        Ok(()) => Ok(JNI_TRUE),
        Err(error) => {
            report(error);
            Ok(JNI_FALSE)
        }
    }
}

/// `dx12DrawIndexedIndirect`: record `ExecuteIndirect(DRAW_INDEXED)` on the open pass.
///
/// The ABI returns `jboolean`; every rejection (no open list, no open pass, a non-buffer or
/// stale `commands` handle, an unaligned/oversized argument range) is `false` plus a logged
/// reason, which is what Java's `Dx12LodRenderer` turns into `IllegalStateException`. The frozen
/// C++ took the same false-return contract (`dx12_device.cpp:5711-5730`).
pub(crate) fn draw_indexed_indirect(
    _env: &mut Env<'_>,
    ctx: jlong,
    commands: jlong,
    offset: jlong,
    draw_count: jint,
) -> JniResult<jboolean> {
    match state::draw_indexed_indirect(
        state::as_handle(ctx),
        state::as_handle(commands),
        offset,
        draw_count,
    ) {
        Ok(()) => Ok(JNI_TRUE),
        Err(error) => {
            report(error);
            Ok(JNI_FALSE)
        }
    }
}

/// `dx12DrawIndirect`: record `ExecuteIndirect(DRAW)` on the open pass.
pub(crate) fn draw_indirect(
    _env: &mut Env<'_>,
    ctx: jlong,
    commands: jlong,
    offset: jlong,
    draw_count: jint,
) -> JniResult<jboolean> {
    match state::draw_indirect(
        state::as_handle(ctx),
        state::as_handle(commands),
        offset,
        draw_count,
    ) {
        Ok(()) => Ok(JNI_TRUE),
        Err(error) => {
            report(error);
            Ok(JNI_FALSE)
        }
    }
}

/// `dx12DrawIndexedIndirectCount`: `ExecuteIndirect` with a GPU-side `UINT` count buffer.
pub(crate) fn draw_indexed_indirect_count(
    _env: &mut Env<'_>,
    ctx: jlong,
    commands: jlong,
    offset: jlong,
    count_buffer: jlong,
    count_offset: jlong,
    max_command_count: jint,
) -> JniResult<jboolean> {
    match state::draw_indexed_indirect_count(
        state::as_handle(ctx),
        state::as_handle(commands),
        offset,
        state::as_handle(count_buffer),
        count_offset,
        max_command_count,
    ) {
        Ok(()) => Ok(JNI_TRUE),
        Err(error) => {
            report(error);
            Ok(JNI_FALSE)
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

/// `dx12RunDxrSmokeTest`: run the W4.0 DXR smoke path and return its one-line result.
///
/// The frozen ABI returns a bare `String` that Java only logs (`Dx12Device.java:157`), so a
/// missing device/DXC/DXR tier is a `DXR smoke: FAIL …` line, never an exception: throwing here
/// would abort the device constructor. The same line is written to `dll-diag.log` so the GPU
/// probe and the in-game log carry identical evidence (`renderer/docs/RT.md` §6).
pub(crate) fn dxr_smoke_test(env: &mut Env<'_>) -> JniResult<jstring> {
    let line = state::dxr_smoke_test();
    redstone_diag::evidence(&line);
    Ok(env.new_string(line)?.into_raw())
}

// -- RT scene (W4.1) ---------------------------------------------------------

/// `vertexStride * vertexCount` bounded by the direct buffer's capacity, like the frozen bridge
/// (`jni_bridge_p68.cpp:48-51`).
fn bounded_bytes(stride: jint, count: jint, capacity: usize) -> usize {
    let product = i64::from(stride).saturating_mul(i64::from(count));
    product.clamp(0, capacity as i64) as usize
}

/// `dx12RtUpdateSection`: hand the packed section bytes to the RT scene decoder.
///
/// The direct buffers are read-only during the call; `vertexStride` is the 32 B packed face
/// record, `vertexCount` the Java-side upper bound (`Dx12RtScene.java:214-234`), and the index
/// bytes are the shared placeholder the decoder never reads. Every rejection is a `false` with a
/// logged reason, never an exception: this runs on a chunk-worker thread.
#[allow(clippy::too_many_arguments)]
pub(crate) fn rt_update_section(
    env: &mut Env<'_>,
    key: jlong,
    layer: jint,
    cx: jint,
    cy: jint,
    cz: jint,
    vertex_buffer: jobject,
    vertex_stride: jint,
    vertex_count: jint,
    index_buffer: jobject,
    index_count: jint,
    index32: jboolean,
) -> JniResult<jboolean> {
    if vertex_buffer.is_null() || index_buffer.is_null() {
        return Ok(JNI_FALSE);
    }
    // SAFETY: both objects are this export's arguments (live local references for the call); the
    // ABI documents them as direct ByteBuffers (`Dx12RtScene.java:286`).
    let vertex_buffer = unsafe { JByteBuffer::from_raw(env, vertex_buffer) };
    let index_buffer = unsafe { JByteBuffer::from_raw(env, index_buffer) };
    let (vertex_pointer, vertex_capacity) = match (
        env.get_direct_buffer_address(&vertex_buffer),
        env.get_direct_buffer_capacity(&vertex_buffer),
    ) {
        (Ok(pointer), Ok(capacity)) if !pointer.is_null() && capacity > 0 => (pointer, capacity),
        _ => return Ok(JNI_FALSE),
    };
    let (index_pointer, index_capacity) = match (
        env.get_direct_buffer_address(&index_buffer),
        env.get_direct_buffer_capacity(&index_buffer),
    ) {
        (Ok(pointer), Ok(capacity)) if !pointer.is_null() && capacity > 0 => (pointer, capacity),
        _ => return Ok(JNI_FALSE),
    };
    let vertex_bytes = bounded_bytes(vertex_stride, vertex_count, vertex_capacity);
    // `jni` 0.22's `jboolean` is a real `bool` (jni-sys 0.4), so no `!= 0` conversion is needed.
    let index_stride = if index32 { 4 } else { 2 };
    let index_bytes = bounded_bytes(index_stride, index_count, index_capacity);
    if vertex_bytes == 0 || index_bytes == 0 {
        return Ok(JNI_FALSE);
    }
    // SAFETY: the direct-buffer mappings are valid for their capacities for the duration of the
    // call; the slices are read-only and do not outlive it.
    let vertex_bytes = unsafe { std::slice::from_raw_parts(vertex_pointer, vertex_bytes) };
    let index_bytes = unsafe { std::slice::from_raw_parts(index_pointer, index_bytes) };
    let upload = SectionUpload {
        key: RtKey::new(key, layer),
        cx,
        cy,
        cz,
        vertex_bytes,
        vertex_stride,
        vertex_count,
        index_bytes,
        index_count,
        index32,
    };
    match state::rt_update_section(upload) {
        Ok(true) => Ok(JNI_TRUE),
        Ok(false) => Ok(JNI_FALSE),
        Err(error) => {
            fail(env, error)?;
            Ok(JNI_FALSE)
        }
    }
}

/// `dx12RtRemoveSection`: drop every layer of one section node.
pub(crate) fn rt_remove_section(env: &mut Env<'_>, key: jlong) -> JniResult<jboolean> {
    match state::rt_remove_section(key) {
        Ok(true) => Ok(JNI_TRUE),
        Ok(false) => Ok(JNI_FALSE),
        Err(error) => {
            fail(env, error)?;
            Ok(JNI_FALSE)
        }
    }
}

/// `dx12RtClearScene`: clear the whole scene (void export, best-effort like the oracle).
pub(crate) fn rt_clear_scene(_env: &mut Env<'_>) -> JniResult<()> {
    if let Err(error) = state::rt_clear_scene() {
        report(error);
    }
    Ok(())
}

/// `dx12RtBuildScene`: record this frame's BLAS/TLAS builds on the open list.
pub(crate) fn rt_build_scene(env: &mut Env<'_>, ctx: jlong) -> JniResult<jboolean> {
    match state::rt_build_scene(state::as_handle(ctx)) {
        Ok(true) => Ok(JNI_TRUE),
        Ok(false) => Ok(JNI_FALSE),
        Err(error) => {
            fail(env, error)?;
            Ok(JNI_FALSE)
        }
    }
}

/// `dx12RtStats`: `sections=%d built=%d tris=%d tlas=%s`.
pub(crate) fn rt_stats(env: &mut Env<'_>) -> JniResult<jstring> {
    Ok(env.new_string(state::rt_stats())?.into_raw())
}

/// `dx12RtSetSunCone`: record the wanted cone half-angle (degrees) and samples per pixel.
pub(crate) fn rt_set_sun_cone(
    _env: &mut Env<'_>,
    angle_deg: jfloat,
    samples: jint,
) -> JniResult<()> {
    if let Err(error) = state::rt_set_sun_cone(angle_deg, samples) {
        report(error);
    }
    Ok(())
}

/// `dx12RtSetBuiltinMode`: the driver's built-in-mode latch (`true` = no shader pack).
pub(crate) fn rt_set_builtin_mode(_env: &mut Env<'_>, enabled: jboolean) -> JniResult<()> {
    if let Err(error) = state::rt_set_builtin_mode(enabled) {
        report(error);
    }
    Ok(())
}

/// `dx12RtEnsurePipeline`: create/rebuild the authored mask RTPSO; `false` on a compile/build
/// failure (the driver then skips the frame's RT pass, exactly like the oracle's `rtEnsurePipeline`).
pub(crate) fn rt_ensure_pipeline(env: &mut Env<'_>) -> JniResult<jboolean> {
    match state::rt_ensure_pipeline() {
        Ok(true) => Ok(JNI_TRUE),
        Ok(false) => Ok(JNI_FALSE),
        Err(error) => {
            fail(env, error)?;
            Ok(JNI_FALSE)
        }
    }
}

/// `dx12RtDispatch`: record the sun-cone mask into the RGBA16F visibility texture.
#[allow(clippy::too_many_arguments)]
pub(crate) fn rt_dispatch(
    env: &mut Env<'_>,
    ctx: jlong,
    depth_view: jlong,
    out_texture: jlong,
    uniform_buffer: jlong,
    uniform_offset: jint,
    width: jint,
    height: jint,
) -> JniResult<jboolean> {
    if uniform_offset < 0 || width <= 0 || height <= 0 {
        report(BridgeError::Argument {
            message: format!(
                "dx12RtDispatch: uniformOffset={uniform_offset} width={width} height={height}"
            ),
        });
        return Ok(JNI_FALSE);
    }
    match state::rt_dispatch(
        state::as_handle(ctx),
        state::as_handle(depth_view),
        state::as_handle(out_texture),
        state::as_handle(uniform_buffer),
        uniform_offset as u32,
        width as u32,
        height as u32,
    ) {
        Ok(true) => Ok(JNI_TRUE),
        Ok(false) => Ok(JNI_FALSE),
        Err(error) => {
            fail(env, error)?;
            Ok(JNI_FALSE)
        }
    }
}

/// `dx12RtMaskStats`: the blocking five-band readback; `null` when unavailable (Java logs it).
pub(crate) fn rt_mask_stats(
    env: &mut Env<'_>,
    texture: jlong,
    tag: jstring,
    label: jstring,
) -> JniResult<jstring> {
    let tag = jstring_text(env, tag)?;
    let label = jstring_text(env, label)?;
    match state::rt_mask_stats(state::as_handle(texture), &tag, &label) {
        Ok(Some(summary)) => Ok(env.new_string(summary)?.into_raw()),
        Ok(None) => Ok(std::ptr::null_mut()),
        Err(error) => {
            report(error);
            Ok(std::ptr::null_mut())
        }
    }
}

/// `dx12RtGlassMask`: read the 4x4 `viewProj` float array and rasterize the glass coverage.
pub(crate) fn rt_glass_mask(
    env: &mut Env<'_>,
    camera: jfloatArray,
    width: jint,
    height: jint,
) -> JniResult<jint> {
    if camera.is_null() || width <= 0 || height <= 0 {
        return Ok(-1);
    }
    // SAFETY: `camera` is this export's live local reference for the call.
    let array = unsafe { JFloatArray::from_raw(env, camera) };
    let mut matrix = [0.0f32; 16];
    match array.get_region(env, 0, &mut matrix) {
        Ok(()) => Ok(state::rt_glass_mask(matrix, width, height)),
        Err(_) => Ok(-1),
    }
}

/// `dx12RtxMaterialsSet`: block table rows `(blockId, linear rgb, sidecar flags)`.
pub(crate) fn rt_materials_set(
    env: &mut Env<'_>,
    count: jint,
    block_ids: jintArray,
    rgb: jfloatArray,
    flags: jintArray,
) -> JniResult<()> {
    let count = usize::try_from(count.max(0)).unwrap_or(0);
    let block_ids = match read_ints(env, block_ids, "dx12RtxMaterialsSet blockIds") {
        Ok(values) => values,
        Err(message) => {
            report(BridgeError::Argument { message });
            return Ok(());
        }
    };
    let rgb = match read_floats(env, rgb, "dx12RtxMaterialsSet rgb") {
        Ok(values) => values,
        Err(message) => {
            report(BridgeError::Argument { message });
            return Ok(());
        }
    };
    let flags = match read_ints(env, flags, "dx12RtxMaterialsSet flags") {
        Ok(values) => values,
        Err(message) => {
            report(BridgeError::Argument { message });
            return Ok(());
        }
    };
    if block_ids.len() < count || rgb.len() < count * 3 || flags.len() < count {
        report(BridgeError::Argument {
            message: format!(
                "dx12RtxMaterialsSet: count={count} but arrays are {} id(s), {} rgb word(s), {} \
                 flag(s)",
                block_ids.len(),
                rgb.len(),
                flags.len()
            ),
        });
        return Ok(());
    }
    if let Err(error) =
        state::rt_materials_set(&block_ids[..count], &rgb[..count * 3], &flags[..count])
    {
        report(error);
    }
    Ok(())
}

/// `dx12RtxMaterialsCount`: block-table rows.
pub(crate) fn rt_materials_count(_env: &mut Env<'_>) -> JniResult<jint> {
    Ok(state::rt_materials_count())
}

/// `dx12RtSectionMaterials`: one node's 16³ block-id grid.
pub(crate) fn rt_section_materials(
    env: &mut Env<'_>,
    node: jlong,
    ids: jintArray,
) -> JniResult<()> {
    let ids = match read_ints(env, ids, "dx12RtSectionMaterials ids") {
        Ok(values) => values,
        Err(message) => {
            report(BridgeError::Argument { message });
            return Ok(());
        }
    };
    if ids.len() < redstone_rt::materials::GRID_CELLS {
        report(BridgeError::Argument {
            message: format!(
                "dx12RtSectionMaterials: node={node} has {} entries, need {}",
                ids.len(),
                redstone_rt::materials::GRID_CELLS
            ),
        });
        return Ok(());
    }
    if let Err(error) = state::rt_section_materials(node, &ids) {
        report(error);
    }
    Ok(())
}

/// `dx12RtMaterialSections`: nodes with a material grid.
pub(crate) fn rt_material_sections(_env: &mut Env<'_>) -> JniResult<jint> {
    Ok(state::rt_material_sections())
}

/// `dx12RtMaterialAt`: block id at a world block position.
pub(crate) fn rt_material_at(_env: &mut Env<'_>, x: jint, y: jint, z: jint) -> JniResult<jint> {
    Ok(state::rt_material_at(x, y, z))
}

/// `dx12RtxMaterialAlbedoAt`: `float[4]` = `[r, g, b, found]`.
pub(crate) fn rt_material_albedo_at(
    env: &mut Env<'_>,
    x: jint,
    y: jint,
    z: jint,
) -> JniResult<jfloatArray> {
    let values = state::rt_material_albedo_at(x, y, z);
    let array = env.new_float_array(values.len())?;
    array.set_region(env, 0, &values)?;
    Ok(array.into_raw())
}

/// `dx12RtxLightsConfigure`: block-light switch + cap.
pub(crate) fn rtx_lights_configure(
    _env: &mut Env<'_>,
    enabled: jboolean,
    max_lights: jint,
) -> JniResult<()> {
    if let Err(error) = state::rtx_lights_configure(enabled, max_lights) {
        report(error);
    }
    Ok(())
}

/// `dx12RtxLightsSet`: replace the packed 8-float light records.
pub(crate) fn rtx_lights_set(env: &mut Env<'_>, count: jint, data: jfloatArray) -> JniResult<()> {
    let count = usize::try_from(count.max(0)).unwrap_or(0);
    let packed = match read_floats(env, data, "dx12RtxLightsSet lights") {
        Ok(values) => values,
        Err(message) => {
            report(BridgeError::Argument { message });
            return Ok(());
        }
    };
    let wanted = count * redstone_rt::lights::FLOATS_PER_LIGHT;
    if packed.len() < wanted {
        report(BridgeError::Argument {
            message: format!(
                "dx12RtxLightsSet: count={count} needs {wanted} floats, got {}",
                packed.len()
            ),
        });
        return Ok(());
    }
    if let Err(error) = state::rtx_lights_set(count as i32, &packed) {
        report(error);
    }
    Ok(())
}

/// `dx12RtxLightsCount`: stored lights (0 when off).
pub(crate) fn rtx_lights_count(_env: &mut Env<'_>) -> JniResult<jint> {
    Ok(state::rtx_lights_count())
}

/// Read the Java 86-float camera block, or report the shape error and return `None`.
fn read_camera_block(env: &Env<'_>, camera: jfloatArray, export: &'static str) -> Option<Vec<f32>> {
    let values = match read_floats(env, camera, export) {
        Ok(values) => values,
        Err(message) => {
            report(BridgeError::Argument { message });
            return None;
        }
    };
    if values.len() < redstone_rt::gbuffer::CAMERA_BLOCK_FLOATS {
        report(BridgeError::Argument {
            message: format!(
                "{export}: camera block has {} float(s), expected {}",
                values.len(),
                redstone_rt::gbuffer::CAMERA_BLOCK_FLOATS
            ),
        });
        return None;
    }
    Some(values)
}

/// `dx12RtGbufferConfigure`: enable/disable the shared guide set (driver-managed, not a switch).
pub(crate) fn rt_gbuffer_configure(_env: &mut Env<'_>, enabled: jboolean) -> JniResult<()> {
    if let Err(error) = state::rt_gbuffer_configure(enabled) {
        report(error);
    }
    Ok(())
}

/// `dx12RtGbufferFrame`: record the shared G-buffer dispatch on the encoder's list.
#[allow(clippy::too_many_arguments)]
pub(crate) fn rt_gbuffer_frame(
    env: &mut Env<'_>,
    ctx: jlong,
    colour: jlong,
    visibility: jlong,
    water_mask: jlong,
    camera: jfloatArray,
    width: jint,
    height: jint,
) -> JniResult<jboolean> {
    if width <= 0 || height <= 0 {
        report(BridgeError::Argument {
            message: format!("dx12RtGbufferFrame: width={width} height={height}"),
        });
        return Ok(JNI_FALSE);
    }
    let Some(camera) = read_camera_block(env, camera, "dx12RtGbufferFrame") else {
        return Ok(JNI_FALSE);
    };
    match state::rt_gbuffer_frame(
        state::as_handle(ctx),
        state::as_handle(colour),
        state::as_handle(visibility),
        state::as_handle(water_mask),
        &camera,
        width as u32,
        height as u32,
    ) {
        Ok(true) => Ok(JNI_TRUE),
        Ok(false) => Ok(JNI_FALSE),
        Err(error) => {
            report(error);
            Ok(JNI_FALSE)
        }
    }
}

/// `dx12RtGbufferStatus`: state + provenance, and the one-shot guide readback when due.
pub(crate) fn rt_gbuffer_status(env: &mut Env<'_>) -> JniResult<jstring> {
    Ok(env.new_string(state::rt_gbuffer_status())?.into_raw())
}

/// `dx12RtHandDenoiseConfigure`: enabled + strength percentage.
pub(crate) fn rt_hand_denoise_configure(
    _env: &mut Env<'_>,
    enabled: jboolean,
    strength_percent: jint,
) -> JniResult<()> {
    if let Err(error) = state::rt_hand_denoise_configure(enabled, strength_percent) {
        report(error);
    }
    Ok(())
}

/// `dx12RtHandDenoiseDispatch`: record the two-pass hand denoiser on the encoder's list.
#[allow(clippy::too_many_arguments)]
pub(crate) fn rt_hand_denoise_dispatch(
    env: &mut Env<'_>,
    ctx: jlong,
    visibility: jlong,
    out_hand: jlong,
    camera: jfloatArray,
    width: jint,
    height: jint,
) -> JniResult<jboolean> {
    if width <= 0 || height <= 0 {
        report(BridgeError::Argument {
            message: format!("dx12RtHandDenoiseDispatch: width={width} height={height}"),
        });
        return Ok(JNI_FALSE);
    }
    let Some(camera) = read_camera_block(env, camera, "dx12RtHandDenoiseDispatch") else {
        return Ok(JNI_FALSE);
    };
    match state::rt_hand_denoise_dispatch(
        state::as_handle(ctx),
        state::as_handle(visibility),
        state::as_handle(out_hand),
        &camera,
        width as u32,
        height as u32,
    ) {
        Ok(true) => Ok(JNI_TRUE),
        Ok(false) => Ok(JNI_FALSE),
        Err(error) => {
            report(error);
            Ok(JNI_FALSE)
        }
    }
}

/// `dx12RtHandDenoiseStatus`: enabled/strength/radius/blend/frames/resets/size.
pub(crate) fn rt_hand_denoise_status(env: &mut Env<'_>) -> JniResult<jstring> {
    Ok(env.new_string(state::rt_hand_denoise_status())?.into_raw())
}

/// `dx12RtxLightingConfigure`: 0 = legacy mask, 1 = RTGI radiance mode.
pub(crate) fn rtx_lighting_configure(_env: &mut Env<'_>, mode: jint) -> JniResult<()> {
    if let Err(error) = state::rt_set_lighting_mode(mode != 0) {
        report(error);
    }
    Ok(())
}

/// `dx12RtDispatchRadiance`: record the radiance pass into the two RGBA16F targets.
#[allow(clippy::too_many_arguments)]
pub(crate) fn rt_dispatch_radiance(
    env: &mut Env<'_>,
    ctx: jlong,
    depth_view: jlong,
    radiance_texture: jlong,
    reference_texture: jlong,
    uniform_buffer: jlong,
    uniform_offset: jint,
    width: jint,
    height: jint,
    camera_x: jfloat,
    camera_y: jfloat,
    camera_z: jfloat,
) -> JniResult<jboolean> {
    if uniform_offset < 0 || width <= 0 || height <= 0 {
        report(BridgeError::Argument {
            message: format!(
                "dx12RtDispatchRadiance: uniformOffset={uniform_offset} width={width} \
                 height={height}"
            ),
        });
        return Ok(JNI_FALSE);
    }
    match state::rt_dispatch_radiance(
        state::as_handle(ctx),
        state::as_handle(depth_view),
        state::as_handle(radiance_texture),
        state::as_handle(reference_texture),
        state::as_handle(uniform_buffer),
        uniform_offset as u32,
        width as u32,
        height as u32,
        camera_x,
        camera_y,
        camera_z,
    ) {
        Ok(true) => Ok(JNI_TRUE),
        Ok(false) => Ok(JNI_FALSE),
        Err(error) => {
            fail(env, error)?;
            Ok(JNI_FALSE)
        }
    }
}

/// `dx12RtRadianceStats`: the five-band radiance summary (null when unavailable).
pub(crate) fn rt_radiance_stats(
    env: &mut Env<'_>,
    texture: jlong,
    tag: jstring,
    label: jstring,
) -> JniResult<jstring> {
    let tag = jstring_text(env, tag)?;
    let label = jstring_text(env, label)?;
    match state::rt_radiance_stats(state::as_handle(texture), &tag, &label) {
        Ok(Some(summary)) => Ok(env.new_string(summary)?.into_raw()),
        Ok(None) => Ok(std::ptr::null_mut()),
        Err(error) => {
            report(error);
            Ok(std::ptr::null_mut())
        }
    }
}

/// `dx12RtDispatchReflections`: record the water-reflection pass.
#[allow(clippy::too_many_arguments)]
pub(crate) fn rt_dispatch_reflections(
    env: &mut Env<'_>,
    ctx: jlong,
    depth_view: jlong,
    output_texture: jlong,
    scene_color_view: jlong,
    uniform_buffer: jlong,
    uniform_offset: jint,
    width: jint,
    height: jint,
    camera_x: jfloat,
    camera_y: jfloat,
    camera_z: jfloat,
) -> JniResult<jboolean> {
    if uniform_offset < 0 || width <= 0 || height <= 0 {
        report(BridgeError::Argument {
            message: format!(
                "dx12RtDispatchReflections: uniformOffset={uniform_offset} width={width} \
                 height={height}"
            ),
        });
        return Ok(JNI_FALSE);
    }
    match state::rt_dispatch_reflections(
        state::as_handle(ctx),
        state::as_handle(depth_view),
        state::as_handle(output_texture),
        state::as_handle(scene_color_view),
        state::as_handle(uniform_buffer),
        uniform_offset as u32,
        width as u32,
        height as u32,
        camera_x,
        camera_y,
        camera_z,
    ) {
        Ok(true) => Ok(JNI_TRUE),
        Ok(false) => Ok(JNI_FALSE),
        Err(error) => {
            fail(env, error)?;
            Ok(JNI_FALSE)
        }
    }
}

/// `dx12RtReflectionStats`: the five-band reflection summary (null when unavailable).
pub(crate) fn rt_reflection_stats(
    env: &mut Env<'_>,
    texture: jlong,
    tag: jstring,
    label: jstring,
) -> JniResult<jstring> {
    let tag = jstring_text(env, tag)?;
    let label = jstring_text(env, label)?;
    match state::rt_reflection_stats(state::as_handle(texture), &tag, &label) {
        Ok(Some(summary)) => Ok(env.new_string(summary)?.into_raw()),
        Ok(None) => Ok(std::ptr::null_mut()),
        Err(error) => {
            report(error);
            Ok(std::ptr::null_mut())
        }
    }
}

/// Copy a Java string argument (`""` for `null`).
fn jstring_text(env: &mut Env<'_>, value: jstring) -> JniResult<String> {
    if value.is_null() {
        return Ok(String::new());
    }
    // SAFETY: `value` is this export's live argument for the call; `JString::from_raw` only wraps
    // the local reference and does not take ownership.
    let string = unsafe { JString::from_raw(env, value) };
    string.try_to_string(env)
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

/// `dx12SetHudOverlay`: pushes/clears the native-resolution GUI colour target.
///
/// The oracle's `setHudOverlayTexture` (`dx12_surface.cpp:1254-1281`) stored the handle and size
/// and logged on change; nothing is recorded here (the composite is part of the next
/// `dx12BlitSurface`). `texture == 0` disables the overlay; an unknown/stale/wrong-kind handle
/// disables it too, with one evidence line, because the export is `void` and Java's
/// `Dx12HudTarget.pushOverlay` runs per frame outside any try/catch.
pub(crate) fn set_hud_overlay(texture: jlong, width: jint, height: jint) {
    state::set_hud_overlay(state::as_handle(texture), width, height);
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

/// `dx12DumpSurfaceToPpm`: `true` only when the whole PPM was written.
///
/// The oracle returned `JNI_FALSE` for every failure path and only printed the reason
/// (`jni_bridge_p5.cpp:699-820`); Java treats `false` as "use the vanilla screenshot fallback"
/// (`Dx12BenchEntrypoint.capturePresentFrame`), so a dump failure is a logged skip, never an
/// exception on the bench path.
pub(crate) fn dump_surface_to_ppm(
    env: &mut Env<'_>,
    surface: jlong,
    path: jstring,
) -> JniResult<jboolean> {
    let path = jstring_text(env, path)?;
    if path.is_empty() {
        report(BridgeError::Argument {
            message: "dx12DumpSurfaceToPpm: the path is empty".to_owned(),
        });
        return Ok(JNI_FALSE);
    }
    match state::dump_surface_to_ppm(state::as_handle(surface), &path) {
        Ok(_report) => Ok(JNI_TRUE),
        Err(error) => {
            report(error);
            Ok(JNI_FALSE)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_exception_class_is_the_oracle_class() {
        assert_eq!(EXCEPTION_CLASS, "java/lang/IllegalStateException");
    }

    #[test]
    fn a_missing_session_reports_a_skip_line_instead_of_panicking() {
        // The DXR smoke export must be callable before `dx12CreateDevice` (the ABI's string
        // contract): no session is a descriptive line, not an exception and not an empty string.
        // The bridge is only locked for the lookup, so this test cannot create a GPU device.
        let line = state::dxr_smoke_test();
        assert!(
            line.starts_with("DXR smoke: "),
            "the export must always return a DXR smoke line, got {line:?}"
        );
    }
}
