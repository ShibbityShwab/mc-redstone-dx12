//! Leased GPU regression for the Java command-layer self-test
//! (`Dx12Backend.selfTestCommandLayer`) that decides whether the client keeps the DX12 backend.
//!
//! The Java path is: write 256 bytes through the transient UPLOAD block, copy them
//! DEFAULT->READBACK, write an 8x8 RGBA8 texture from a second transient slice (compact 32 B
//! rows -> the S5 repack), copy the texture back through the compact per-row readback, submit,
//! `createFence()` (target = `dx12GetFenceValue` + 1), `awaitCompletion`, then verify every byte.
//!
//! It starts failing intermittently when the fence token is computed from a queue-fence counter
//! that does **not** include submissions made by a context with its own [`CommandSync`] — the
//! DXR smoke probe in `Dx12Device`'s constructor is exactly such a submitter. This test
//! reproduces that ordering deterministically and then exercises the exact buffer + texture
//! round trip many times.
//!
//! ```powershell
//! python factory/cli.py lease acquire --kind gpu --owner w5-selftest --ttl 1800 --json
//! $env:DX12_WORKSPACE = (Resolve-Path ..).Path
//! cargo test -p redstone-gpu --test self_test_command_layer_gpu -- --ignored --nocapture
//! ```

use redstone_gpu::cmd::{CommandContext, CommandSync};
use redstone_gpu::contracts::BufferDescription;
use redstone_gpu::resource::{
    Buffer, BufferUsage, MapAccess, Texture, TextureDescription, TextureUsage,
};
use redstone_gpu::{Device, GpuFormat};

const BUFFER_BYTES: usize = 256;
const TEX_SIDE: u32 = 8;
const TEX_ROW_BYTES: usize = TEX_SIDE as usize * 4;
const TEX_BYTES: usize = TEX_ROW_BYTES * TEX_SIDE as usize;
/// The Java transient staging block is 512 KiB with 512-byte suballocations: the buffer upload
/// lands at offset 0 and the 8x8 texture upload at offset 512.
const STAGING_BYTES: u64 = 512 * 1024;
const TEX_STAGING_OFFSET: u64 = 512;
const ITERATIONS: usize = 25;

fn pattern(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i & 0xFF) as u8).collect()
}

fn write_staging(staging: &mut Buffer, offset: u64, data: &[u8]) {
    let mut range = staging
        .map(MapAccess::Write, offset, data.len() as u64)
        .expect("map staging for write");
    range.as_mut_slice().copy_from_slice(data);
}

fn read_exact(buffer: &mut Buffer, len: usize) -> Vec<u8> {
    let range = buffer
        .map(MapAccess::Read, 0, len as u64)
        .expect("map readback");
    range.as_slice().to_vec()
}

/// The failure diagnostic the Java self-test could not print: the first mismatch with its
/// neighbours and the copy/readback footprint the bytes belong to.
#[track_caller]
fn assert_bytes(label: &str, actual: &[u8], expected: &[u8], shape: &str) {
    let Some(index) = actual.iter().zip(expected).position(|(a, e)| a != e) else {
        assert_eq!(
            actual.len(),
            expected.len(),
            "{label}: readback length mismatch ({shape})"
        );
        return;
    };
    let start = index.saturating_sub(8);
    let end = (index + 8).min(actual.len());
    let hex = |bytes: &[u8]| {
        bytes
            .iter()
            .map(|b| format!("0x{b:02X}"))
            .collect::<Vec<_>>()
            .join(",")
    };
    panic!(
        "{label} mismatch at {index}: expected=0x{:02X} actual=0x{:02X} \
         actual[{start}..{end}]=[{}] expected[{start}..{end}]=[{}] ({shape})",
        expected[index],
        actual[index],
        hex(&actual[start..end]),
        hex(&expected[start..end]),
    );
}

/// A submitter with its **own** [`CommandSync`] and a non-empty list, i.e. the DXR smoke probe
/// that runs inside `Dx12Device`'s constructor. It signals the device queue fence without the
/// Java session's sync learning the value.
fn submit_out_of_band(device: &Device) {
    let mut staging = Buffer::create(
        device,
        BufferUsage::UPLOAD,
        BufferDescription::for_buffer(1, 256).expect("staging desc"),
    )
    .expect("staging");
    let destination = Buffer::create(
        device,
        BufferUsage::from_raw(BufferUsage::COPY),
        BufferDescription::for_buffer(1, 256).expect("dst desc"),
    )
    .expect("dst");
    write_staging(&mut staging, 0, &pattern(256));

    let mut context = CommandContext::new(device, CommandSync::new()).expect("out-of-band context");
    context.begin(device).expect("begin");
    context
        .copy_buffer_to_buffer(&staging, 0, &destination, 0, 256)
        .expect("copy");
    let ticket = context.submit(device).expect("submit");
    context
        .wait_for_fence(device, ticket, None)
        .expect("wait for the out-of-band submit");
    assert!(
        ticket.value() > 0,
        "the out-of-band submit must advance the device queue fence"
    );
}

#[test]
#[ignore = "creates a D3D12 device and submits GPU work; run under the factory GPU lease"]
fn command_self_test_token_survives_an_out_of_band_submit() {
    let device = redstone_gpu::device_smoke_test().expect("device");

    // The session's sync exists before the out-of-band submitter, exactly like the JNI session.
    let session_sync = CommandSync::new();
    submit_out_of_band(&device);
    assert_eq!(
        device.fence().next_value(),
        1,
        "the out-of-band submit signalled the device fence"
    );

    // Creating the self-test encoder must make the session sync follow the device counter: the
    // Java `createFence()` token is `dx12GetFenceValue() + 1`, and `dx12GetFenceValue` reads this
    // sync. Without the attachment the token below is 1 (already complete) while the self-test's
    // own submission signals 2, so `awaitCompletion` returns before the copy runs.
    let mut context = CommandContext::new(&device, session_sync.clone()).expect("context");
    assert_eq!(
        session_sync.queue_fence_value(),
        device.fence().next_value(),
        "the session sync must mirror the device queue fence"
    );

    let mut staging = Buffer::create(
        &device,
        BufferUsage::UPLOAD,
        BufferDescription::for_buffer(1, STAGING_BYTES).expect("staging desc"),
    )
    .expect("staging");
    let src = Buffer::create(
        &device,
        BufferUsage::from_raw(BufferUsage::COPY),
        BufferDescription::for_buffer(1, BUFFER_BYTES as u64).expect("src desc"),
    )
    .expect("src");
    let mut dst = Buffer::create(
        &device,
        BufferUsage::READBACK,
        BufferDescription::for_buffer(1, BUFFER_BYTES as u64).expect("dst desc"),
    )
    .expect("dst");
    let format = GpuFormat::try_new(6).expect("RGBA8_UNORM");
    let texture = Texture::create(
        &device,
        &TextureDescription::texture_2d(format, TEX_SIDE, TEX_SIDE)
            .expect("texture desc")
            .with_usage(TextureUsage::from_raw(TextureUsage::TEXTURE_BINDING))
            .expect("texture usage"),
    )
    .expect("texture");
    let mut tex_dst = Buffer::create(
        &device,
        BufferUsage::READBACK,
        BufferDescription::for_buffer(1, TEX_BYTES as u64).expect("tex readback desc"),
    )
    .expect("tex readback");

    let buffer_pattern = pattern(BUFFER_BYTES);
    let tex_pattern = pattern(TEX_BYTES);
    for iteration in 0..ITERATIONS {
        write_staging(&mut staging, 0, &buffer_pattern);
        write_staging(&mut staging, TEX_STAGING_OFFSET, &tex_pattern);

        context.begin(&device).expect("begin");
        context
            .copy_buffer_to_buffer(&staging, 0, &src, 0, BUFFER_BYTES as u64)
            .expect("staging -> src");
        context
            .copy_buffer_to_buffer(&src, 0, &dst, 0, BUFFER_BYTES as u64)
            .expect("src -> dst");
        context
            .copy_buffer_to_texture(
                &device,
                &mut staging,
                TEX_STAGING_OFFSET,
                TEX_SIDE,
                TEX_SIDE,
                &texture,
                0,
                0,
                0,
                0,
                TEX_SIDE,
                TEX_SIDE,
            )
            .expect("staging -> texture");
        context
            .copy_texture_to_buffer(&texture, 0, 0, 0, 0, TEX_SIDE, TEX_SIDE, &tex_dst, 0)
            .expect("texture -> readback");

        // Exactly `Dx12CommandEncoderBackend.createFence()`: the current session fence + 1.
        let token = session_sync.queue_fence_value() + 1;
        let ticket = context.submit(&device).expect("submit");
        assert_eq!(
            token,
            ticket.value(),
            "iteration {iteration}: the Java fence token must be this submission's own signal \
             (session_sync={} device_fence={} ticket={}); otherwise awaitCompletion returns \
             before the copy executes",
            session_sync.queue_fence_value(),
            device.fence().next_value(),
            ticket.value()
        );
        context
            .wait_for_fence(&device, ticket, None)
            .expect("wait for the self-test submit");

        let buffer_actual = read_exact(&mut dst, BUFFER_BYTES);
        assert_bytes(
            &format!("iteration {iteration}: 256-byte buffer copy readback"),
            &buffer_actual,
            &buffer_pattern,
            "copy width=256 height=1 row_pitch=256 src_offset=0 dst_offset=0",
        );

        let tex_actual = read_exact(&mut tex_dst, TEX_BYTES);
        let mut first_channels = Vec::with_capacity((TEX_SIDE * TEX_SIDE) as usize);
        for row in 0..TEX_SIDE as usize {
            for col in 0..TEX_SIDE as usize {
                first_channels.push(tex_pattern[(row * TEX_SIDE as usize + col) * 4]);
            }
        }
        let compact_first: Vec<u8> = tex_actual.iter().step_by(4).copied().collect();
        assert_bytes(
            &format!("iteration {iteration}: 8x8 RGBA8 texture copy readback"),
            &compact_first,
            &first_channels,
            "compact per-row readback width=8 height=8 row_bytes=32 dst_offset=0 \
             readback_row_pitch=32 (S5 residual)",
        );

        context.flush_deletes();
    }

    context.destroy(&device).expect("destroy the context");
    println!(
        "PASS: {ITERATIONS} x (256-byte buffer write/copy/readback + 8x8 RGBA8 texture \
         write/copy/readback) with the Java fence token semantics; device fence={}",
        device.fence().next_value()
    );
}
