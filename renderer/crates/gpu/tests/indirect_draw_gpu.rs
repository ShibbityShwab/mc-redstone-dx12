//! Leased GPU regression for the real `ExecuteIndirect` path
//! (`dx12DrawIndexedIndirect` / `dx12DrawIndirect` / the orphan
//! `dx12DrawIndexedIndirectCount`).
//!
//! The test records three offscreen passes into a 64x8 RGBA8 target. Every pass clears the
//! target to black, records exactly one indirect draw (a fullscreen red triangle) and copies the
//! target back:
//!
//! 1. `draw_indexed_indirect` with one 20-byte `D3D12_DRAW_INDEXED_ARGUMENTS` record,
//! 2. `draw_indexed_indirect_count` with a GPU-side count buffer holding `1`,
//! 3. `draw_indirect` with one 16-byte `D3D12_DRAW_ARGUMENTS` record.
//!
//! A missed `ExecuteIndirect` leaves the black clear in place, so the pixel assertion fails; a
//! wrong byte stride (16 vs 20) makes the runtime read garbage/misaligned arguments and the
//! debug layer reports it. The test also asserts the typed false paths a caller can hit:
//! no open list, no open render pass, an unaligned argument offset and an out-of-range draw
//! count. With `DX12_DEBUG_LAYER=1` the validation window must be clean and the device must not
//! be removed (DRED).
//!
//! ```powershell
//! python factory/cli.py lease acquire --kind gpu --owner w5-indirect --ttl 900 --json
//! $env:DX12_WORKSPACE = (Resolve-Path ..).Path
//! $env:DX12_DEBUG_LAYER = "1"
//! cd renderer
//! cargo test -p redstone-gpu --test indirect_draw_gpu -- --ignored --nocapture
//! python factory/cli.py lease release --kind gpu --id <leaseId from the acquire output>
//! ```

use std::ffi::c_void;

use redstone_gpu::cmd::{
    ColorAttachment, CommandContext, CommandError, CommandSync, ValidationTail,
};
use redstone_gpu::contracts::BufferDescription;
use redstone_gpu::pipeline::{
    ColorTargetDescription, CullMode, FillMode, GraphicsPipelineDesc, PipelineCache,
    PrimitiveTopology, RasterizerState, RootSignatureCache, VertexElement,
};
use redstone_gpu::resource::{
    Buffer, BufferUsage, MapAccess, Texture, TextureDescription, TextureUsage,
};
use redstone_gpu::{Device, GpuFormat};

/// Render-target width: 64 * 4 B = a 256-byte row, so the legal (padded) readback path is used
/// instead of the compact per-row S5 residual.
const WIDTH: u32 = 64;
const HEIGHT: u32 = 8;
const PIXEL_BYTES: usize = 4;
const READBACK_BYTES: usize = (WIDTH as usize) * (HEIGHT as usize) * PIXEL_BYTES;

const VERTEX_BYTES: usize = 3 * 8;
const INDEX_BYTES: usize = 8; // three u16 indices plus two padding bytes
const INDEXED_ARGS_BYTES: usize = 20;
const DRAW_ARGS_BYTES: usize = 16;
const COUNT_BYTES: usize = 4;
const STAGING_BYTES: u64 = 256;

const VERTEX_OFFSET: u64 = 0;
const INDEX_OFFSET: u64 = 32;
const INDEXED_ARGS_OFFSET: u64 = 64;
const DRAW_ARGS_OFFSET: u64 = 96;
const COUNT_OFFSET: u64 = 128;

const CLEAR: [f32; 4] = [0.0, 0.0, 0.0, 0.0];
const RED: [u8; 4] = [255, 0, 0, 255];

/// The fullscreen triangle: one big triangle covers every pixel, so no rasterisation rule
/// (edge function orientation, sample position) can make the expected pixel set ambiguous.
const VERTEX_SHADER: &str = "\
struct VsIn { float2 position : POSITION; };
struct VsOut { float4 position : SV_Position; };
VsOut main(VsIn input) {
    VsOut output;
    output.position = float4(input.position, 0.0f, 1.0f);
    return output;
}
";

const PIXEL_SHADER: &str = "\
struct PsIn { float4 position : SV_Position; };
float4 main(PsIn input) : SV_Target {
    return float4(1.0f, 0.0f, 0.0f, 1.0f);
}
";

fn compile_shader(source: &str, target: &'static [u8]) -> Vec<u8> {
    use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
    use windows::Win32::Graphics::Direct3D::{ID3DBlob, ID3DInclude};
    use windows::core::PCSTR;

    const SOURCE_NAME: &[u8] = b"indirect_draw_gpu.hlsl\0";
    const ENTRY: &[u8] = b"main\0";

    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    // SAFETY: `source` is a live UTF-8 slice (HLSL is ASCII here), the three NUL-terminated
    // byte strings outlive the call, and `code`/`errors` are writable out parameters that
    // receive owned blobs. No include handler is needed.
    let result = unsafe {
        D3DCompile(
            source.as_ptr().cast::<c_void>(),
            source.len(),
            PCSTR::from_raw(SOURCE_NAME.as_ptr()),
            None,
            None::<&ID3DInclude>,
            PCSTR::from_raw(ENTRY.as_ptr()),
            PCSTR::from_raw(target.as_ptr()),
            0,
            0,
            &mut code,
            Some(&mut errors),
        )
    };
    if let Err(error) = result {
        let message = errors
            .as_ref()
            .map(|blob| {
                // SAFETY: the blob is live and owns its buffer for the duration of the copy.
                unsafe {
                    String::from_utf8_lossy(std::slice::from_raw_parts(
                        blob.GetBufferPointer().cast::<u8>(),
                        blob.GetBufferSize(),
                    ))
                    .into_owned()
                }
            })
            .unwrap_or_default();
        panic!(
            "D3DCompile({:?}) failed: HRESULT 0x{:08X}: {message}",
            target,
            error.code().0
        );
    }
    let blob = code.expect("D3DCompile reported success without a bytecode blob");
    // SAFETY: as above; the bytes are copied into a `Vec` before the blob drops.
    unsafe {
        std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize())
            .to_vec()
    }
}

fn vertex_bytes() -> Vec<u8> {
    let mut bytes = Vec::with_capacity(VERTEX_BYTES);
    for position in [[-1.0f32, -1.0], [3.0, -1.0], [-1.0, 3.0]] {
        for component in position {
            bytes.extend_from_slice(&component.to_le_bytes());
        }
    }
    bytes
}

fn index_bytes() -> Vec<u8> {
    let mut bytes = Vec::with_capacity(INDEX_BYTES);
    for index in [0u16, 1, 2] {
        bytes.extend_from_slice(&index.to_le_bytes());
    }
    bytes.resize(INDEX_BYTES, 0);
    bytes
}

/// One `D3D12_DRAW_INDEXED_ARGUMENTS`: indexCount, instanceCount, startIndexLocation,
/// baseVertexLocation (i32), startInstanceLocation.
fn indexed_args_bytes() -> Vec<u8> {
    let mut bytes = Vec::with_capacity(INDEXED_ARGS_BYTES);
    for value in [3u32, 1, 0] {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    bytes.extend_from_slice(&0i32.to_le_bytes());
    bytes.extend_from_slice(&0u32.to_le_bytes());
    bytes
}

/// One `D3D12_DRAW_ARGUMENTS`: vertexCount, instanceCount, startVertexLocation,
/// startInstanceLocation.
fn draw_args_bytes() -> Vec<u8> {
    let mut bytes = Vec::with_capacity(DRAW_ARGS_BYTES);
    for value in [3u32, 1, 0, 0] {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    bytes
}

fn count_bytes() -> Vec<u8> {
    1u32.to_le_bytes().to_vec()
}

fn write_staging(staging: &mut Buffer, offset: u64, data: &[u8]) {
    let mut range = staging
        .map(MapAccess::Write, offset, data.len() as u64)
        .expect("map staging for write");
    range.as_mut_slice().copy_from_slice(data);
}

fn read_pixels(readback: &mut Buffer) -> Vec<u8> {
    let range = readback
        .map(MapAccess::Read, 0, READBACK_BYTES as u64)
        .expect("map readback");
    range.as_slice().to_vec()
}

fn drain_validation(device: &Device, tail: Option<&mut ValidationTail>) {
    let samples = device.drain_info_queue();
    if let Some(tail) = tail {
        tail.note_infoqueue(samples.len());
        tail.drain();
    }
}

#[track_caller]
fn assert_red(label: &str, pixels: &[u8]) {
    assert_eq!(pixels.len(), READBACK_BYTES, "{label}: readback length");
    for index in 0..(pixels.len() / PIXEL_BYTES) {
        let pixel = &pixels[index * PIXEL_BYTES..(index + 1) * PIXEL_BYTES];
        assert_eq!(
            pixel, RED,
            "{label}: pixel {index} is {pixel:?}, expected the indirect draw's red \
             (a black pixel means ExecuteIndirect never ran)"
        );
    }
}

#[test]
#[ignore = "creates a D3D12 device and submits GPU work; run under the factory GPU lease"]
fn indirect_draws_reach_the_offscreen_target() {
    let device = redstone_gpu::device_smoke_test().expect("device");
    let validation_on = device.info_queue_available();
    let mut validation_tail = ValidationTail::open();
    if validation_on {
        assert!(
            validation_tail.is_some(),
            "DX12_DEBUG_LAYER=1 but the validation sink has no session line for pid {} at {}",
            std::process::id(),
            redstone_diag::validation_log_path().display()
        );
    }

    let format = GpuFormat::try_new(6).expect("RGBA8_UNORM ordinal");
    let usage = TextureUsage::from_raw(TextureUsage::RENDER_TARGET.raw() | TextureUsage::COPY_SRC);
    let description = TextureDescription::texture_2d(format, WIDTH, HEIGHT)
        .expect("texture description")
        .with_usage(usage)
        .expect("texture usage");
    let target = Texture::create(&device, &description).expect("render target");

    let mut staging = Buffer::create(
        &device,
        BufferUsage::UPLOAD,
        BufferDescription::for_buffer(1, STAGING_BYTES).expect("staging description"),
    )
    .expect("staging buffer");
    write_staging(&mut staging, VERTEX_OFFSET, &vertex_bytes());
    write_staging(&mut staging, INDEX_OFFSET, &index_bytes());
    write_staging(&mut staging, INDEXED_ARGS_OFFSET, &indexed_args_bytes());
    write_staging(&mut staging, DRAW_ARGS_OFFSET, &draw_args_bytes());
    write_staging(&mut staging, COUNT_OFFSET, &count_bytes());

    let vertex_buffer = Buffer::create(
        &device,
        BufferUsage::from_raw(BufferUsage::COPY),
        BufferDescription::for_buffer(8, VERTEX_BYTES as u64).expect("vertex description"),
    )
    .expect("vertex buffer");
    let index_buffer = Buffer::create(
        &device,
        BufferUsage::from_raw(BufferUsage::COPY),
        BufferDescription::for_buffer(2, INDEX_BYTES as u64).expect("index description"),
    )
    .expect("index buffer");
    let indexed_args = Buffer::create(
        &device,
        BufferUsage::from_raw(BufferUsage::COPY),
        BufferDescription::for_buffer(20, INDEXED_ARGS_BYTES as u64)
            .expect("indexed args description"),
    )
    .expect("indexed args buffer");
    let draw_args = Buffer::create(
        &device,
        BufferUsage::from_raw(BufferUsage::COPY),
        BufferDescription::for_buffer(16, DRAW_ARGS_BYTES as u64).expect("draw args description"),
    )
    .expect("draw args buffer");
    let count_buffer = Buffer::create(
        &device,
        BufferUsage::from_raw(BufferUsage::COPY),
        BufferDescription::for_buffer(4, COUNT_BYTES as u64).expect("count description"),
    )
    .expect("count buffer");
    let mut readback = Buffer::create(
        &device,
        BufferUsage::READBACK,
        BufferDescription::for_buffer(1, READBACK_BYTES as u64).expect("readback description"),
    )
    .expect("readback buffer");

    let mut pipelines = PipelineCache::new();
    let mut roots = RootSignatureCache::new();
    let vertex_format = GpuFormat::try_new(45).expect("RG32_FLOAT ordinal");
    let pipeline = GraphicsPipelineDesc::new(
        compile_shader(VERTEX_SHADER, b"vs_5_1\0"),
        compile_shader(PIXEL_SHADER, b"ps_5_1\0"),
    )
    .with_color_targets(vec![ColorTargetDescription::opaque(format)])
    .with_topology(PrimitiveTopology::Triangles)
    .with_vertex_elements(vec![VertexElement::new(0, 0, vertex_format, 0, "POSITION")])
    .with_rasterizer(RasterizerState {
        fill: FillMode::Solid,
        cull: CullMode::None,
        front_counter_clockwise: false,
    })
    .with_name("indirect-draw-gpu-test");
    let pipeline = pipelines
        .get_or_create(&device, &pipeline, &mut roots)
        .expect("graphics pipeline");

    let mut context = CommandContext::new(&device, CommandSync::new()).expect("command context");

    // A closed-list indirect draw is `NoOpenList`, before any argument inspection.
    assert!(matches!(
        context.draw_indexed_indirect(&device, &indexed_args, 0, 1),
        Err(CommandError::NoOpenList { .. })
    ));
    assert!(matches!(
        context.draw_indirect(&device, &draw_args, 0, 1),
        Err(CommandError::NoOpenList { .. })
    ));

    // -- list 1: upload the geometry/args, then the indexed indirect draw -----------------
    context.begin(&device).expect("begin list 1");
    context
        .copy_buffer_to_buffer(
            &staging,
            VERTEX_OFFSET,
            &vertex_buffer,
            0,
            VERTEX_BYTES as u64,
        )
        .expect("upload vertices");
    context
        .copy_buffer_to_buffer(&staging, INDEX_OFFSET, &index_buffer, 0, INDEX_BYTES as u64)
        .expect("upload indices");
    context
        .copy_buffer_to_buffer(
            &staging,
            INDEXED_ARGS_OFFSET,
            &indexed_args,
            0,
            INDEXED_ARGS_BYTES as u64,
        )
        .expect("upload indexed args");
    context
        .copy_buffer_to_buffer(
            &staging,
            DRAW_ARGS_OFFSET,
            &draw_args,
            0,
            DRAW_ARGS_BYTES as u64,
        )
        .expect("upload draw args");
    context
        .copy_buffer_to_buffer(&staging, COUNT_OFFSET, &count_buffer, 0, COUNT_BYTES as u64)
        .expect("upload count");

    context
        .begin_render_pass(
            &device,
            &[ColorAttachment::new(&target).with_clear(CLEAR)],
            None,
            None,
        )
        .expect("begin pass 1");

    // The false paths a caller can hit while the list and pass are open.
    assert!(matches!(
        context.draw_indexed_indirect(&device, &indexed_args, 2, 1),
        Err(CommandError::UnalignedIndirect {
            field: "offset",
            ..
        })
    ));
    assert!(matches!(
        context.draw_indexed_indirect(&device, &indexed_args, 0, 2),
        Err(CommandError::RangeOutOfBounds { .. })
    ));
    context
        .draw_indexed_indirect(&device, &indexed_args, 0, 0)
        .expect("a zero draw count is a no-op, not a failure");

    context
        .set_pipeline(&pipeline, false)
        .expect("bind pipeline");
    context
        .set_vertex_buffer(0, &vertex_buffer, 0)
        .expect("bind vertices");
    context
        .set_index_buffer(&index_buffer, false)
        .expect("bind indices");
    context
        .draw_indexed_indirect(&device, &indexed_args, 0, 1)
        .expect("indexed indirect draw");
    context.end_render_pass().expect("end pass 1");
    context
        .copy_texture_to_buffer(&target, 0, 0, 0, 0, WIDTH, HEIGHT, &readback, 0)
        .expect("read back pass 1");
    let ticket = context.submit(&device).expect("submit list 1");
    context
        .wait_for_fence(&device, ticket, None)
        .expect("wait list 1");
    assert_eq!(
        device.removed_reason(),
        0,
        "device removed by drawIndexedIndirect"
    );
    drain_validation(&device, validation_tail.as_mut());
    assert_red("drawIndexedIndirect", &read_pixels(&mut readback));

    // -- list 2: the GPU-counted variant -------------------------------------------------
    context.begin(&device).expect("begin list 2");
    // An open list without an open render pass is the second typed rejection.
    assert!(matches!(
        context.draw_indexed_indirect_count(&device, &indexed_args, 0, &count_buffer, 0, 1),
        Err(CommandError::NoRenderPass { .. })
    ));
    context
        .begin_render_pass(
            &device,
            &[ColorAttachment::new(&target).with_clear(CLEAR)],
            None,
            None,
        )
        .expect("begin pass 2");
    assert!(matches!(
        context.draw_indexed_indirect_count(&device, &indexed_args, 0, &count_buffer, 6, 1),
        Err(CommandError::UnalignedIndirect {
            field: "countOffset",
            ..
        })
    ));
    context
        .set_pipeline(&pipeline, false)
        .expect("bind pipeline");
    context
        .set_vertex_buffer(0, &vertex_buffer, 0)
        .expect("bind vertices");
    context
        .set_index_buffer(&index_buffer, false)
        .expect("bind indices");
    context
        .draw_indexed_indirect_count(&device, &indexed_args, 0, &count_buffer, 0, 1)
        .expect("indexed indirect count draw");
    context.end_render_pass().expect("end pass 2");
    context
        .copy_texture_to_buffer(&target, 0, 0, 0, 0, WIDTH, HEIGHT, &readback, 0)
        .expect("read back pass 2");
    let ticket = context.submit(&device).expect("submit list 2");
    context
        .wait_for_fence(&device, ticket, None)
        .expect("wait list 2");
    assert_eq!(
        device.removed_reason(),
        0,
        "device removed by drawIndexedIndirectCount"
    );
    drain_validation(&device, validation_tail.as_mut());
    assert_red("drawIndexedIndirectCount", &read_pixels(&mut readback));

    // -- list 3: the non-indexed indirect draw -------------------------------------------
    context.begin(&device).expect("begin list 3");
    context
        .begin_render_pass(
            &device,
            &[ColorAttachment::new(&target).with_clear(CLEAR)],
            None,
            None,
        )
        .expect("begin pass 3");
    context
        .set_pipeline(&pipeline, false)
        .expect("bind pipeline");
    context
        .set_vertex_buffer(0, &vertex_buffer, 0)
        .expect("bind vertices");
    context
        .draw_indirect(&device, &draw_args, 0, 1)
        .expect("non-indexed indirect draw");
    context.end_render_pass().expect("end pass 3");
    context
        .copy_texture_to_buffer(&target, 0, 0, 0, 0, WIDTH, HEIGHT, &readback, 0)
        .expect("read back pass 3");
    // The closed-list rejection is also exercised after a submit closed the previous list; do
    // it on a fresh state so the next `submit` is not confused by an already-closed list.
    let ticket = context.submit(&device).expect("submit list 3");
    context
        .wait_for_fence(&device, ticket, None)
        .expect("wait list 3");
    assert_eq!(device.removed_reason(), 0, "device removed by drawIndirect");
    drain_validation(&device, validation_tail.as_mut());
    assert_red("drawIndirect", &read_pixels(&mut readback));

    assert!(matches!(
        context.draw_indexed_indirect(&device, &indexed_args, 0, 1),
        Err(CommandError::NoOpenList { .. })
    ));

    let stats = context.stats();
    assert_eq!(stats.indirect_draws, 3, "one indirect draw per pass");
    assert_eq!(stats.draws, 3, "indirect draws are draws for the stats");
    let counts = validation_tail.as_ref().map(ValidationTail::counts);
    let validation_text = match &counts {
        Some(counts) if validation_on => {
            assert!(
                counts.is_clean(),
                "validation session dirty: {}",
                counts.summary()
            );
            format!("validation=on clean=yes ({})", counts.summary())
        }
        _ => "validation=off (no InfoQueue; not asserted)".to_owned(),
    };
    context.destroy(&device).expect("destroy the context");
    println!(
        "PASS: drawIndexedIndirect + drawIndexedIndirectCount + drawIndirect each rendered the \
         expected {} pixels of {WIDTH}x{HEIGHT} RGBA8; fence={} {validation_text} draws={} \
         indirect={} barriers={}",
        (WIDTH * HEIGHT),
        ticket.value(),
        stats.draws,
        stats.indirect_draws,
        stats.transition_barriers
    );
}
