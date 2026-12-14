//! Offline JNI marshalling microbenchmark for the per-draw `dx12PushDescriptors` shape.
//!
//! The product bridge (`renderer/crates/native/src/bridge.rs`, `build_push_requests`) reads six
//! parallel Java arrays per draw. Before this harness existed, the only per-draw measurement was
//! the GPU layer (`crates/gpu/tests/draw_path_perf_gpu.rs`), which calls the Rust command layer
//! directly and therefore cannot see JNI transitions or array-region copies. This crate measures
//! exactly that half on a real JVM, with **no D3D12 device** and no GPU lease:
//!
//! * `pushCurrent` — the pre-optimisation bridge shape: six `Get<Type>ArrayLength` calls through
//!   the `jni` crate's safe wrappers (which `ExceptionCheck` before and after each table call),
//!   then `Get<Type>ArrayRegion` for every array the binding kinds need.
//! * `pushGuarded` — **the shape this branch ships**: the same all-six length contract (the C++
//!   oracle rejected a short array even when the binding kinds never read it), but each length
//!   is one raw `GetArrayLength` instead of the safe wrapper's three table calls. Region reads
//!   stay on the safe wrappers.
//! * `pushLean` — diagnostic only, not shippable: with the six length checks removed a short
//!   *unused* array is accepted, which the verifier flagged as a contract defect. Kept to price
//!   the contract.
//! * `pushRaw` — contract-valid alternative: raw length checks plus raw `Get<Type>ArrayRegion`
//!   reads (one post-`ExceptionCheck` each), like the frozen C++ bridge
//!   (`native/src/jni_bridge_p6.cpp:90-109`).
//! * `pushPacked` — the ABI v2 candidate shape: the Java side writes fixed-strided records into a
//!   reusable direct `ByteBuffer`, and the export does one `GetDirectBufferAddress` plus a linear
//!   parse. No per-binding array copies and no per-array table calls.
//! * `noop` — an empty export, the JNI transition floor.
//!
//! Every variant returns a checksum over the parsed records so the JIT cannot eliminate the work,
//! and `JniBench.java` asserts the variants agree before timing them.
//!
//! THIS CRATE IS NOT THE PRODUCT. It links no renderer crate, exports no ABI v1 symbol and is its
//! own Cargo workspace (`renderer/tools/jni-bench`).

#![allow(unsafe_code)]
#![allow(non_snake_case)]

use jni::Env;
use jni::EnvUnowned;
use jni::errors::{Result as JniResult, ThrowRuntimeExAndDefault};
use jni::objects::{JByteBuffer, JClass, JIntArray, JLongArray};
use jni::sys::*;

use std::cell::RefCell;

/// The binding kinds the bridge decodes (`state::PushBindingKind` ordinals).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    ConstantBuffer,
    Texture,
    TexelBuffer,
    StructuredBuffer,
    StorageBuffer,
}

/// Decode the Java `type` ordinal exactly like `state::push_binding_kind`.
fn binding_kind(ordinal: i32) -> Option<Kind> {
    match ordinal {
        0 => Some(Kind::ConstantBuffer),
        1 | 3 | 4 | 7 => Some(Kind::Texture),
        2 => Some(Kind::TexelBuffer),
        5 => Some(Kind::StorageBuffer),
        6 => Some(Kind::StructuredBuffer),
        _ => None,
    }
}

/// One parsed binding; layout matches what the real bridge builds.
#[derive(Default, Clone, Copy)]
struct Request {
    kind_ordinal: i32,
    buffer: i64,
    offset: i64,
    length: i64,
    texel_format: i32,
    view: i64,
}

#[derive(Default)]
struct Scratch {
    types: Vec<i32>,
    buffers: Vec<i64>,
    offsets: Vec<i64>,
    lengths: Vec<i64>,
    texel_formats: Vec<i32>,
    views: Vec<i64>,
    requests: Vec<Request>,
}

thread_local! {
    static SCRATCH: RefCell<Scratch> = RefCell::new(Scratch::default());
}

fn checksum(requests: &[Request]) -> jlong {
    let mut sum = 0x9E37_79B9_7F4A_7C15u64;
    for request in requests {
        sum = sum
            .wrapping_mul(31)
            .wrapping_add(request.kind_ordinal as u64)
            .wrapping_add(request.buffer as u64)
            .wrapping_add(request.offset as u64)
            .wrapping_add(request.length as u64)
            .wrapping_add(request.texel_format as u64)
            .wrapping_add(request.view as u64);
    }
    sum as jlong
}

// -- current / lean safe wrappers (copied from bridge.rs) ---------------------

fn jni_array_len_int(env: &Env<'_>, raw: jintArray) -> Result<usize, String> {
    if raw.is_null() {
        return Ok(0);
    }
    // SAFETY: `raw` is this export's array argument, a live local reference for the call.
    let array = unsafe { JIntArray::from_raw(env, raw) };
    array
        .len(env)
        .map_err(|error| format!("len error: {error}"))
}

fn jni_array_len_long(env: &Env<'_>, raw: jlongArray) -> Result<usize, String> {
    if raw.is_null() {
        return Ok(0);
    }
    // SAFETY: as above.
    let array = unsafe { JLongArray::from_raw(env, raw) };
    array
        .len(env)
        .map_err(|error| format!("len error: {error}"))
}

fn read_ints_exact(
    env: &Env<'_>,
    raw: jintArray,
    count: usize,
    out: &mut Vec<i32>,
) -> Result<(), String> {
    // SAFETY: `raw` is this export's array argument, a live local reference for the call.
    let array = unsafe { JIntArray::from_raw(env, raw) };
    out.clear();
    out.resize(count, 0);
    array
        .get_region(env, 0, &mut out[..count])
        .map_err(|error| format!("read error: {error}"))
}

fn read_longs_exact(
    env: &Env<'_>,
    raw: jlongArray,
    count: usize,
    out: &mut Vec<i64>,
) -> Result<(), String> {
    // SAFETY: as above.
    let array = unsafe { JLongArray::from_raw(env, raw) };
    out.clear();
    out.resize(count, 0);
    array
        .get_region(env, 0, &mut out[..count])
        .map_err(|error| format!("read error: {error}"))
}

/// Needs scan shared by `current` and `lean` (the bridge's post-`types` scan).
fn scan_needs(types: &[i32]) -> (bool, bool, bool) {
    let mut needs_buffers = false;
    let mut needs_lengths = false;
    let mut needs_views = false;
    for ordinal in types {
        if matches!(
            binding_kind(*ordinal),
            Some(
                Kind::ConstantBuffer
                    | Kind::TexelBuffer
                    | Kind::StructuredBuffer
                    | Kind::StorageBuffer
            )
        ) {
            needs_buffers = true;
        }
        if matches!(
            binding_kind(*ordinal),
            Some(Kind::TexelBuffer | Kind::StructuredBuffer | Kind::StorageBuffer)
        ) {
            needs_lengths = true;
        }
        if matches!(binding_kind(*ordinal), Some(Kind::Texture)) {
            needs_views = true;
        }
    }
    (needs_buffers, needs_lengths, needs_views)
}

fn fill_requests(
    scratch: &mut Scratch,
    count: usize,
    needs: (bool, bool, bool),
) -> Result<(), String> {
    let (needs_buffers, needs_lengths, needs_views) = needs;
    scratch.requests.clear();
    for index in 0..count {
        // Decoding the kind is part of the real path (it decides which fields are read), so a
        // failed decode must fail the benchmark run too, not silently skip the entry.
        binding_kind(scratch.types[index]).ok_or_else(|| format!("bad type at {index}"))?;
        scratch.requests.push(Request {
            kind_ordinal: scratch.types[index],
            buffer: if needs_buffers {
                scratch.buffers[index]
            } else {
                0
            },
            offset: if needs_buffers {
                scratch.offsets[index]
            } else {
                0
            },
            length: if needs_lengths {
                scratch.lengths[index]
            } else {
                0
            },
            texel_format: if needs_lengths {
                scratch.texel_formats[index]
            } else {
                0
            },
            view: if needs_views { scratch.views[index] } else { 0 },
        });
    }
    Ok(())
}

fn kind_ordinal_of(kind: Kind) -> i32 {
    match kind {
        Kind::ConstantBuffer => 0,
        Kind::Texture => 1,
        Kind::TexelBuffer => 2,
        Kind::StructuredBuffer => 6,
        Kind::StorageBuffer => 5,
    }
}

/// Read the arrays the decoded kinds need and build the request list.
#[allow(clippy::too_many_arguments)]
fn read_and_build(
    env: &Env<'_>,
    count: usize,
    types: jintArray,
    buffers: jlongArray,
    offsets: jlongArray,
    lengths: jlongArray,
    texel_formats: jintArray,
    views: jlongArray,
    scratch: &mut Scratch,
) -> Result<jlong, String> {
    read_ints_exact(env, types, count, &mut scratch.types)?;
    let needs = scan_needs(&scratch.types[..count]);
    if needs.0 {
        read_longs_exact(env, buffers, count, &mut scratch.buffers)?;
        read_longs_exact(env, offsets, count, &mut scratch.offsets)?;
    }
    if needs.1 {
        read_longs_exact(env, lengths, count, &mut scratch.lengths)?;
        read_ints_exact(env, texel_formats, count, &mut scratch.texel_formats)?;
    }
    if needs.2 {
        read_longs_exact(env, views, count, &mut scratch.views)?;
    }
    fill_requests(scratch, count, needs)?;
    Ok(checksum(&scratch.requests))
}

// -- raw batch ---------------------------------------------------------------

/// `GetArrayLength` through the raw `JNIEnv` table (one call, no pre/post checks).
fn raw_array_len(env: &Env<'_>, array: jarray) -> usize {
    if array.is_null() {
        return 0;
    }
    let raw = env.get_raw();
    // SAFETY: `raw` is the live environment for this export, `array` is a live argument, and
    // `GetArrayLength` is JNI 1.1 API that cannot raise an exception.
    let functions = unsafe { *raw };
    let table = unsafe { &(*functions).v1_1 };
    let len = unsafe { (table.GetArrayLength)(raw, array) };
    usize::try_from(len).unwrap_or(0)
}

/// The oracle's all-six length contract, with one raw table call per array.
#[allow(clippy::too_many_arguments)]
fn check_all_lengths(
    env: &Env<'_>,
    count: usize,
    types: jintArray,
    buffers: jlongArray,
    offsets: jlongArray,
    lengths: jlongArray,
    texel_formats: jintArray,
    views: jlongArray,
) -> Result<(), String> {
    for (name, len) in [
        ("types", raw_array_len(env, types)),
        ("buffers", raw_array_len(env, buffers)),
        ("offsets", raw_array_len(env, offsets)),
        ("lengths", raw_array_len(env, lengths)),
        ("texelFormats", raw_array_len(env, texel_formats)),
        ("views", raw_array_len(env, views)),
    ] {
        if len < count {
            return Err(format!(
                "parallel array {name} has {len} entries but count is {count}"
            ));
        }
    }
    Ok(())
}

/// One array read through the raw `JNIEnv` function table.
///
/// `jni-sys` models the interface as a union of versioned structs; the array-region calls are
/// JNI 1.1 API, so they live in the `v1_1` member (the same entry the `jni` crate's safe
/// wrapper calls). `Get<Type>ArrayRegion` returns `void` and signals a short array by raising
/// `ArrayIndexOutOfBoundsException`, so the post-call `ExceptionCheck` is mandatory — the raw
/// path still saves the *pre*-call check the safe wrapper performs.
///
/// # Safety
///
/// `env` must be a live JNI environment for the current thread with no pending exception, and
/// `array` a live local reference owned by this export. `out` must have exactly `count`
/// writable elements.
unsafe fn raw_int_region(env: &Env<'_>, array: jintArray, count: usize, out: &mut [i32]) -> bool {
    let raw = env.get_raw();
    let functions = unsafe { *raw };
    let table = unsafe { &(*functions).v1_1 };
    unsafe { (table.GetIntArrayRegion)(raw, array, 0, count as jsize, out.as_mut_ptr()) };
    !env.exception_check()
}

/// # Safety
///
/// Same contract as [`raw_int_region`].
unsafe fn raw_long_region(env: &Env<'_>, array: jlongArray, count: usize, out: &mut [i64]) -> bool {
    let raw = env.get_raw();
    let functions = unsafe { *raw };
    let table = unsafe { &(*functions).v1_1 };
    unsafe { (table.GetLongArrayRegion)(raw, array, 0, count as jsize, out.as_mut_ptr()) };
    !env.exception_check()
}

/// The full push marshalling, parameterised by which read strategy is measured.
#[allow(clippy::too_many_arguments)]
fn marshal(
    env: &Env<'_>,
    count: jint,
    types: jintArray,
    buffers: jlongArray,
    offsets: jlongArray,
    lengths: jlongArray,
    texel_formats: jintArray,
    views: jlongArray,
    strategy: Strategy,
) -> Result<jlong, String> {
    if count < 0 {
        return Err(format!("negative count {count}"));
    }
    let count = count as usize;
    if count == 0 {
        return Ok(checksum(&[]));
    }
    SCRATCH.with(|cell| {
        let scenario =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<jlong, String> {
                let mut scratch = cell.borrow_mut();
                match strategy {
                    Strategy::Current => {
                        let lengths_of = [
                            jni_array_len_int(env, types)?,
                            jni_array_len_long(env, buffers)?,
                            jni_array_len_long(env, offsets)?,
                            jni_array_len_long(env, lengths)?,
                            jni_array_len_int(env, texel_formats)?,
                            jni_array_len_long(env, views)?,
                        ];
                        if lengths_of.iter().any(|len| *len < count) {
                            return Err("short array".to_owned());
                        }
                        read_and_build(
                            env,
                            count,
                            types,
                            buffers,
                            offsets,
                            lengths,
                            texel_formats,
                            views,
                            &mut scratch,
                        )
                    }
                    // Contract-valid shape shipped by the bridge: all six lengths, one raw call each.
                    Strategy::Guarded => {
                        check_all_lengths(
                            env,
                            count,
                            types,
                            buffers,
                            offsets,
                            lengths,
                            texel_formats,
                            views,
                        )?;
                        read_and_build(
                            env,
                            count,
                            types,
                            buffers,
                            offsets,
                            lengths,
                            texel_formats,
                            views,
                            &mut scratch,
                        )
                    }
                    // Diagnostic only: no length checks, so a short unused array is accepted.
                    Strategy::Lean => read_and_build(
                        env,
                        count,
                        types,
                        buffers,
                        offsets,
                        lengths,
                        texel_formats,
                        views,
                        &mut scratch,
                    ),
                    Strategy::Raw => {
                        // Contract-valid alternative: raw length checks plus raw region reads (the
                        // safe wrappers call `ExceptionCheck` before and after every table call).
                        check_all_lengths(
                            env,
                            count,
                            types,
                            buffers,
                            offsets,
                            lengths,
                            texel_formats,
                            views,
                        )?;
                        if env.exception_check() {
                            return Err("pending exception".to_owned());
                        }
                        scratch.types.clear();
                        scratch.types.resize(count, 0);
                        // SAFETY: `types` is this export's live array; the scratch has `count` slots.
                        if !unsafe { raw_int_region(env, types, count, &mut scratch.types) } {
                            env.exception_clear();
                            return Err("types short".to_owned());
                        }
                        let needs = scan_needs(&scratch.types[..count]);
                        if needs.0 {
                            scratch.buffers.clear();
                            scratch.buffers.resize(count, 0);
                            scratch.offsets.clear();
                            scratch.offsets.resize(count, 0);
                            // SAFETY: as for `types`; a failed read leaves a pending exception, so the
                            // next read only runs after the failure is cleared and reported.
                            let buffers_ok = unsafe {
                                raw_long_region(env, buffers, count, &mut scratch.buffers)
                            };
                            if !buffers_ok {
                                env.exception_clear();
                                return Err("buffers short".to_owned());
                            }
                            let offsets_ok = unsafe {
                                raw_long_region(env, offsets, count, &mut scratch.offsets)
                            };
                            if !offsets_ok {
                                env.exception_clear();
                                return Err("offsets short".to_owned());
                            }
                        }
                        if needs.1 {
                            scratch.lengths.clear();
                            scratch.lengths.resize(count, 0);
                            scratch.texel_formats.clear();
                            scratch.texel_formats.resize(count, 0);
                            let lengths_ok = unsafe {
                                raw_long_region(env, lengths, count, &mut scratch.lengths)
                            };
                            if !lengths_ok {
                                env.exception_clear();
                                return Err("lengths short".to_owned());
                            }
                            let texel_ok = unsafe {
                                raw_int_region(
                                    env,
                                    texel_formats,
                                    count,
                                    &mut scratch.texel_formats,
                                )
                            };
                            if !texel_ok {
                                env.exception_clear();
                                return Err("texelFormats short".to_owned());
                            }
                        }
                        if needs.2 {
                            scratch.views.clear();
                            scratch.views.resize(count, 0);
                            let views_ok =
                                unsafe { raw_long_region(env, views, count, &mut scratch.views) };
                            if !views_ok {
                                env.exception_clear();
                                return Err("views short".to_owned());
                            }
                        }
                        fill_requests(&mut scratch, count, needs)?;
                        Ok(checksum(&scratch.requests))
                    }
                }
            }));
        match scenario {
            Ok(result) => result,
            Err(_) => Err("panic".to_owned()),
        }
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Strategy {
    Current,
    Guarded,
    Lean,
    Raw,
}

macro_rules! push_export {
    ($name:ident, $strategy:expr) => {
        #[unsafe(no_mangle)]
        pub extern "system" fn $name(
            mut env: EnvUnowned<'_>,
            _class: JClass<'_>,
            count: jint,
            types: jintArray,
            buffers: jlongArray,
            offsets: jlongArray,
            lengths: jlongArray,
            texelFormats: jintArray,
            views: jlongArray,
        ) -> jlong {
            env.with_env(|env| -> JniResult<jlong> {
                match marshal(
                    env,
                    count,
                    types,
                    buffers,
                    offsets,
                    lengths,
                    texelFormats,
                    views,
                    $strategy,
                ) {
                    Ok(value) => Ok(value),
                    Err(message) => {
                        let _ = env.throw_new(
                            jni::strings::JNIString::new("java/lang/IllegalStateException"),
                            jni::strings::JNIString::new(message),
                        );
                        Ok(0)
                    }
                }
            })
            .resolve::<ThrowRuntimeExAndDefault>()
        }
    };
}

push_export!(Java_jnibench_JniBench_pushCurrent, Strategy::Current);
push_export!(Java_jnibench_JniBench_pushGuarded, Strategy::Guarded);
push_export!(Java_jnibench_JniBench_pushLean, Strategy::Lean);
push_export!(Java_jnibench_JniBench_pushRaw, Strategy::Raw);

/// Baseline: an empty native call (the JNI transition + this wrapper's `catch_unwind`).
#[unsafe(no_mangle)]
pub extern "system" fn Java_jnibench_JniBench_noop(
    mut env: EnvUnowned<'_>,
    _class: JClass<'_>,
    value: jlong,
) -> jlong {
    env.with_env(|_env| -> JniResult<jlong> { Ok(value) })
        .resolve::<ThrowRuntimeExAndDefault>()
}

/// ABI v2 candidate shape: one direct `ByteBuffer` of fixed-strided records.
///
/// Record layout (48 bytes, little endian, written by Java `ByteBuffer`/`LongBuffer`):
/// `[0] type ordinal | [8] buffer handle | [16] offset | [24] length | [32] view handle |
/// [40] texel format / stride (i32 in the low half)`.
#[unsafe(no_mangle)]
#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub extern "system" fn Java_jnibench_JniBench_pushPacked(
    mut env: EnvUnowned<'_>,
    _class: JClass<'_>,
    buffer: jobject,
    count: jint,
) -> jlong {
    env.with_env(|env| -> JniResult<jlong> {
        if count < 0 {
            return Ok(0);
        }
        let count = count as usize;
        if count == 0 {
            return Ok(0);
        }
        // SAFETY: `buffer` is this export's live direct-ByteBuffer argument.
        let byte_buffer = unsafe { JByteBuffer::from_raw(env, buffer) };
        let address = match env.get_direct_buffer_address(&byte_buffer) {
            Ok(address) => address,
            Err(_) => return Ok(0),
        };
        let capacity = match env.get_direct_buffer_capacity(&byte_buffer) {
            Ok(capacity) => capacity,
            Err(_) => return Ok(0),
        };
        if address.is_null() || capacity < count * 48 {
            return Ok(0);
        }
        // SAFETY: the direct buffer's capacity was checked; Java keeps it reachable for the call.
        let records = unsafe { std::slice::from_raw_parts(address as *const i64, count * 6) };
        let mut sum = 0x9E37_79B9_7F4A_7C15u64;
        for record in records.as_chunks::<6>().0 {
            let ordinal = record[0] as i32;
            let kind = match binding_kind(ordinal) {
                Some(kind) => kind,
                None => return Ok(0),
            };
            sum = sum
                .wrapping_mul(31)
                .wrapping_add(ordinal as u64)
                .wrapping_add(record[1] as u64)
                .wrapping_add(record[2] as u64)
                .wrapping_add(record[3] as u64)
                .wrapping_add(record[4] as u64)
                .wrapping_add(record[5] as u64)
                .wrapping_add(kind_ordinal_of(kind) as u64);
        }
        Ok(session_checksum(sum))
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}
thread_local! {
    static SUM: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

fn session_checksum(value: u64) -> jlong {
    SUM.with(|sum| {
        sum.set(sum.get().wrapping_add(value));
        sum.get() as jlong
    })
}
