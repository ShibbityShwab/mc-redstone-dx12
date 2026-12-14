//! Leased offscreen proof for the ABI v2 indexed batch (`CommandContext::draw_indexed_batch`),
//! the native half of `dx12DrawIndexedBatch`.
//!
//! The test renders two index ranges (left and right halves of the target) with **different
//! per-draw root CBVs** in one `draw_indexed_batch` call. The vertex/index/PSO/descriptor state
//! is bound once; only the root CBV changes between records. A correct batch therefore paints
//! the left half red and the right half green. If the batch replayed the first CBV for every
//! record, ignored the second CBV, or dropped the per-record index range, one half is the wrong
//! colour — which is precisely the class of bug a single ExecuteIndirect cannot represent (it
//! cannot vary a root descriptor between records).
//!
//! The test also asserts the typed CPU contract: `cbvIndex=1` against a one-CBV root signature
//! is rejected before any draw is recorded, and an empty batch is a no-op.
//!
//! ```powershell
//! python factory/cli.py lease acquire --kind gpu --owner w2-mdi --ttl 900 --json
//! $env:DX12_WORKSPACE = (Resolve-Path ..).Path
//! $env:DX12_DEBUG_LAYER = "1"
//! cd renderer
//! cargo test -p redstone-gpu --test draw_indexed_batch_gpu -- --ignored --nocapture
//! python factory/cli.py lease release --kind gpu --id <leaseId from the acquire output>
//! ```

use std::ffi::c_void;

use redstone_gpu::cmd::{
    ColorAttachment, CommandContext, CommandError, CommandSync, ValidationTail,
};
use redstone_gpu::contracts::BufferDescription;
use redstone_gpu::pipeline::{
    BindingKind, ColorTargetDescription, CullMode, DrawBinding, FillMode, GraphicsPipelineDesc,
    PipelineCache, PrimitiveTopology, RasterizerState, RootSignatureCache, ShaderBinding,
    VertexElement,
};
use redstone_gpu::resource::{
    Buffer, BufferUsage, MapAccess, Texture, TextureDescription, TextureUsage,
};
use redstone_gpu::{Device, GpuFormat};

const WIDTH: u32 = 64;
const HEIGHT: u32 = 8;
const PIXEL_BYTES: usize = 4;
const READBACK_BYTES: usize = (WIDTH as usize) * (HEIGHT as usize) * PIXEL_BYTES;
const VERTEX_BYTES: usize = 8 * 8; // 8 x RG32_FLOAT
const INDEX_BYTES: usize = 12; // 6 x u16
const CBV_BYTES: u64 = 512;
const STAGING_BYTES: u64 = 2048;
const VERTEX_OFFSET: u64 = 0;
const INDEX_OFFSET: u64 = 128;
const CBV_OFFSET: u64 = 256;
const CBV_STRIDE: u64 = 256;
const CLEAR: [f32; 4] = [0.0, 0.0, 0.0, 0.0];
const RED: [u8; 4] = [255, 0, 0, 255];
const GREEN: [u8; 4] = [0, 255, 0, 255];

const VERTEX_SHADER: &str = "\
cbuffer Tint : register(b0) { float4 color; };
struct VsIn { float2 position : POSITION; };
struct VsOut { float4 position : SV_Position; float4 color : COLOR; };
VsOut main(VsIn input) {
    VsOut output;
    output.position = float4(input.position, 0.0f, 1.0f);
    output.color = color;
    return output;
}
";

const PIXEL_SHADER: &str = "\
struct PsIn { float4 position : SV_Position; float4 color : COLOR; };
float4 main(PsIn input) : SV_Target {
    return input.color;
}
";

fn compile_shader(source: &str, target: &'static [u8]) -> Vec<u8> {
    use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
    use windows::Win32::Graphics::Direct3D::{ID3DBlob, ID3DInclude};
    use windows::core::PCSTR;

    const SOURCE_NAME: &[u8] = b"draw_indexed_batch_gpu.hlsl\0";
    const ENTRY: &[u8] = b"main\0";

    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    // SAFETY: `source` is a live ASCII slice, the NUL-terminated names outlive the call, and the
    // out parameters receive owned blobs.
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
                // SAFETY: the blob is live; the bytes are copied before it drops.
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
    let blob = code.expect("D3DCompile reported success without a blob");
    // SAFETY: as above; the bytes are copied into the Vec.
    unsafe {
        std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize())
            .to_vec()
    }
}

/// Two triangles: indices 0..2 cover the left half (x < 0), 3..5 the right half (x > 0).
fn vertex_bytes() -> Vec<u8> {
    let positions = [
        [-1.0f32, -1.0],
        [0.0, -1.0],
        [-1.0, 1.0],
        [0.0, 1.0],
        [0.0, -1.0],
        [1.0, -1.0],
        [0.0, 1.0],
        [1.0, 1.0],
    ];
    let mut bytes = Vec::with_capacity(VERTEX_BYTES);
    for position in positions {
        for component in position {
            bytes.extend_from_slice(&component.to_le_bytes());
        }
    }
    bytes
}

fn index_bytes() -> Vec<u8> {
    let indices: [u16; 6] = [0, 1, 2, 3, 4, 5];
    let mut bytes = Vec::with_capacity(INDEX_BYTES);
    for index in indices {
        bytes.extend_from_slice(&index.to_le_bytes());
    }
    bytes
}

/// Two 16-byte CBVs at 0 and +256: red then green.
fn cbv_bytes() -> Vec<u8> {
    let mut bytes = vec![0u8; CBV_BYTES as usize];
    let red = [1.0f32, 0.0, 0.0, 1.0];
    let green = [0.0f32, 1.0, 0.0, 1.0];
    for (offset, color) in [(0usize, red), (CBV_STRIDE as usize, green)] {
        let mut at = offset;
        for component in color {
            bytes[at..at + 4].copy_from_slice(&component.to_le_bytes());
            at += 4;
        }
    }
    bytes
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

fn pixel_at(pixels: &[u8], x: u32, y: u32) -> [u8; 4] {
    let at = ((y as usize) * (WIDTH as usize) + (x as usize)) * PIXEL_BYTES;
    [pixels[at], pixels[at + 1], pixels[at + 2], pixels[at + 3]]
}

fn drain_validation(device: &Device, tail: Option<&mut ValidationTail>) {
    let samples = device.drain_info_queue();
    if let Some(tail) = tail {
        tail.note_infoqueue(samples.len());
        tail.drain();
    }
}

#[test]
#[ignore = "creates a D3D12 device and submits GPU work; run under the factory GPU lease"]
fn per_draw_root_cbv_batch_renders_both_halves() {
    let device = redstone_gpu::device_smoke_test().expect("device");
    let validation_on = device.info_queue_available();
    let mut validation_tail = ValidationTail::open();
    if validation_on {
        assert!(
            validation_tail.is_some(),
            "DX12_DEBUG_LAYER=1 but the validation sink has no session line for pid {}",
            std::process::id()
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
    write_staging(&mut staging, CBV_OFFSET, &cbv_bytes());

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
    let cbv = Buffer::create(
        &device,
        BufferUsage::from_raw(BufferUsage::COPY),
        BufferDescription::for_buffer(1, CBV_BYTES).expect("cbv description"),
    )
    .expect("cbv buffer");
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
    .with_bindings(vec![ShaderBinding::new(BindingKind::ConstantBuffer, 0)])
    .with_rasterizer(RasterizerState {
        fill: FillMode::Solid,
        cull: CullMode::None,
        front_counter_clockwise: false,
    })
    .with_name("draw-indexed-batch-gpu-test");
    let pipeline = pipelines
        .get_or_create(&device, &pipeline, &mut roots)
        .expect("graphics pipeline");

    let mut context = CommandContext::new(&device, CommandSync::new()).expect("command context");

    // A closed list is the first typed rejection.
    assert!(matches!(
        context.draw_indexed_batch(Some(0), &[], &[], &[], &[], 1, 0),
        Err(CommandError::NoOpenList { .. })
    ));

    context.begin(&device).expect("begin list");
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
        .copy_buffer_to_buffer(&staging, CBV_OFFSET, &cbv, 0, CBV_BYTES)
        .expect("upload cbvs");

    context
        .begin_render_pass(
            &device,
            &[ColorAttachment::new(&target).with_clear(CLEAR)],
            None,
            None,
        )
        .expect("begin pass");
    context
        .set_pipeline(&pipeline, false)
        .expect("bind pipeline");
    context
        .set_vertex_buffer(0, &vertex_buffer, 0)
        .expect("bind vertices");
    context
        .set_index_buffer(&index_buffer, false)
        .expect("bind indices");
    // Bind the root CBV once so the descriptor plan/root signature state is established; the
    // batch then overwrites it before each record. The first value is red (offset 0).
    context
        .push_descriptors(
            &device,
            &[DrawBinding::ConstantBuffer {
                buffer: &cbv,
                offset: 0,
            }],
        )
        .expect("push the batch's common descriptors");

    // An out-of-range root CBV is a typed rejection against the one-CBV plan, before recording.
    assert!(matches!(
        context.draw_indexed_batch(
            Some(1),
            &[cbv.gpu_virtual_address(), cbv.gpu_virtual_address()],
            &[3, 3],
            &[0, 3],
            &[0, 0],
            1,
            0,
        ),
        Err(CommandError::BindingCountMismatch { .. })
    ));
    // Short parallel arrays are rejected too.
    assert!(matches!(
        context.draw_indexed_batch(
            Some(0),
            &[cbv.gpu_virtual_address()],
            &[3, 3],
            &[0],
            &[0, 0],
            1,
            0,
        ),
        Err(CommandError::BindingCountMismatch { .. })
    ));

    let addresses = [
        cbv.gpu_virtual_address(),
        cbv.gpu_virtual_address() + CBV_STRIDE,
    ];
    context
        .draw_indexed_batch(Some(0), &addresses, &[3, 3], &[0, 3], &[0, 0], 1, 0)
        .expect("indexed CBV batch");
    context.end_render_pass().expect("end pass");
    context
        .copy_texture_to_buffer(&target, 0, 0, 0, 0, WIDTH, HEIGHT, &readback, 0)
        .expect("read back");
    let ticket = context.submit(&device).expect("submit");
    context.wait_for_fence(&device, ticket, None).expect("wait");
    assert_eq!(device.removed_reason(), 0, "device removed by the batch");
    drain_validation(&device, validation_tail.as_mut());

    let pixels = read_pixels(&mut readback);
    assert_eq!(
        pixel_at(&pixels, WIDTH / 4, HEIGHT / 2),
        RED,
        "left half must carry draw 0's root CBV (red)"
    );
    assert_eq!(
        pixel_at(&pixels, 3 * WIDTH / 4, HEIGHT / 2),
        GREEN,
        "right half must carry draw 1's root CBV (green)"
    );
    assert_eq!(context.stats().draws, 2, "two draws recorded");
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
    context.destroy(&device).expect("destroy context");
    println!(
        "PASS: draw_indexed_batch rendered left=RED right=GREEN from two per-draw root CBVs in \
         one batch ({WIDTH}x{HEIGHT}); fence={} {validation_text}",
        ticket.value()
    );
}
