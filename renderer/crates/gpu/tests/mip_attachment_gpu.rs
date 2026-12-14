//! Leased GPU regression: a render pass whose colour attachment is a **mip level** must size its
//! viewport from that level, not from the base texture.
//!
//! 26.4 uploads the texture atlas one mip level at a time (`TextureAtlas.mipViews[level]`, passed
//! through `colorMips[i] = baseMip`). The pre-fix `CommandContext::begin_render_pass` derived the
//! attachment size from `Texture::width()/height()` — the **base** size — so a mip-level pass got a
//! viewport `2^mip` times too large: only the top-left fraction of each sprite landed in the mip.
//! Mip 0 (every near surface) stayed correct, which is why static parity passed while distant
//! terrain sampled dark/zoomed atlas levels (the frozen dynamic gap).
//!
//! This test renders a **left-half quad** into mip 1 of a 64x64 RGBA8 texture
//! (`AttachmentSize::for_mip_level(64, 64, 1)` = 32x32):
//!
//! * correct viewport (32x32): the left 16 columns are filled, the right 16 are the clear colour;
//! * pre-fix viewport (64x64): the quad maps to viewport x 0..32, i.e. **all 32 columns** of the
//!   32-wide mip.
//!
//! The readback is the mechanical before/after proof; it also exercises the same
//! `with_mip(1)` + clear + draw + copy path the atlas upload uses.
//!
//! ```powershell
//! python factory/cli.py lease acquire --kind gpu --owner w5-material --ttl 1800 --json
//! $env:DX12_WORKSPACE = (Resolve-Path ..).Path
//! cd renderer
//! cargo test --release -p redstone-gpu --test mip_attachment_gpu -- --ignored --nocapture
//! ```
//!
//! With `DX12_DEBUG_LAYER=1` the debug layer must stay clean (`ValidationTail`): a wrong viewport
//! is not itself a validation error, but the pass/clear/copy path must not introduce one.

use std::ffi::c_void;
use std::time::Duration;

use redstone_gpu::cmd::{ColorAttachment, CommandContext, CommandSync, ValidationTail};
use redstone_gpu::contracts::BufferDescription;
use redstone_gpu::pipeline::{
    ColorTargetDescription, CullMode, FillMode, GraphicsPipelineDesc, PipelineCache,
    PrimitiveTopology, RasterizerState, RootSignatureCache,
};
use redstone_gpu::resource::{
    Buffer, BufferUsage, MapAccess, Texture, TextureDescription, TextureUsage,
};
use redstone_gpu::{Device, GpuFormat};

const BASE_SIDE: u32 = 64;
const MIP: u32 = 1;
const MIP_SIDE: u32 = BASE_SIDE >> MIP; // 32
const READBACK_BYTES: u64 = MIP_SIDE as u64 * MIP_SIDE as u64 * 4;
/// The optimized clear value for an RGBA8 colour target (`ClearHint::COLOR_ZERO`), so the debug
/// layer does not raise WARNING 820.
const CLEAR: [f32; 4] = [0.0, 0.0, 0.0, 0.0];
/// The opaque fill colour: exactly representable in RGBA8 UNORM.
const FILL: [f32; 4] = [1.0, 0.0, 0.0, 1.0];

/// A left-half rectangle (NDC x in [-1, 0]) built from `SV_VertexID`, no vertex buffer needed.
const VERTEX_SHADER: &str = "\
float4 main(uint id : SV_VertexID) : SV_Position {
    float2 corners[6] = {
        float2(-1.0, -1.0), float2(0.0, -1.0), float2(0.0, 1.0),
        float2(0.0, 1.0), float2(-1.0, 1.0), float2(-1.0, -1.0)
    };
    return float4(corners[id].x, corners[id].y, 0.5, 1.0);
}
";

const PIXEL_SHADER: &str = "\
float4 main() : SV_Target { return float4(1.0, 0.0, 0.0, 1.0); }
";

fn compile_shader(source: &str, target: &'static [u8]) -> Vec<u8> {
    use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
    use windows::Win32::Graphics::Direct3D::{ID3DBlob, ID3DInclude};
    use windows::core::PCSTR;

    const SOURCE_NAME: &[u8] = b"mip_attachment_gpu.hlsl\0";
    const ENTRY: &[u8] = b"main\0";
    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    // SAFETY: `source` is a live ASCII slice, the NUL-terminated names outlive the call, and the
    // blobs are owned out parameters. No include handler is needed.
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
            "D3DCompile({target:?}) failed: HRESULT 0x{:08X}: {message}",
            error.code().0
        );
    }
    let blob = code.expect("D3DCompile reported success without a bytecode blob");
    // SAFETY: the bytes are copied into a `Vec` before the blob drops.
    unsafe {
        std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize())
            .to_vec()
    }
}

fn mip_texture(device: &Device, usage: TextureUsage) -> Texture {
    let format = GpuFormat::try_new(6).expect("RGBA8_UNORM");
    Texture::create(
        device,
        &TextureDescription::texture_2d(format, BASE_SIDE, BASE_SIDE)
            .expect("texture desc")
            .with_mip_levels(2)
            .expect("two mip levels")
            .with_usage(usage)
            .expect("texture usage"),
    )
    .expect("two-mip texture")
}

fn read_mip(device: &Device, context: &mut CommandContext, target: &Texture) -> Vec<u8> {
    let mut readback = Buffer::create(
        device,
        BufferUsage::READBACK,
        BufferDescription::for_buffer(1, READBACK_BYTES).expect("readback desc"),
    )
    .expect("readback buffer");
    context.begin(device).expect("begin readback list");
    context
        .copy_texture_to_buffer(target, MIP, 0, 0, 0, MIP_SIDE, MIP_SIDE, &readback, 0)
        .expect("copy mip 1 to the readback buffer");
    let ticket = context.submit(device).expect("submit readback");
    context
        .wait_for_fence(device, ticket, Some(Duration::from_secs(5)))
        .expect("wait readback");
    let bytes = readback
        .map(MapAccess::Read, 0, READBACK_BYTES)
        .expect("map readback")
        .as_slice()
        .to_vec();
    context.flush_deletes();
    bytes
}

fn drain_validation(device: &Device, tail: Option<&mut ValidationTail>) {
    let samples = device.drain_info_queue();
    if let Some(tail) = tail {
        tail.note_infoqueue(samples.len());
        tail.drain();
    }
}

fn pixel(bytes: &[u8], x: u32, y: u32) -> [u8; 4] {
    let offset = ((y * MIP_SIDE + x) * 4) as usize;
    [
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ]
}

#[test]
#[ignore = "creates a D3D12 device and submits GPU work; run under the factory GPU lease"]
fn mip_level_attachment_uses_the_level_viewport() {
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

    let target = mip_texture(
        &device,
        TextureUsage::from_raw(TextureUsage::TEXTURE_BINDING | TextureUsage::RENDER_ATTACHMENT),
    );
    let format = target.description().format();
    let mut pipelines = PipelineCache::new();
    let mut roots = RootSignatureCache::new();
    let pipeline = pipelines
        .get_or_create(
            &device,
            &GraphicsPipelineDesc::new(
                compile_shader(VERTEX_SHADER, b"vs_5_1\0"),
                compile_shader(PIXEL_SHADER, b"ps_5_1\0"),
            )
            .with_color_targets(vec![ColorTargetDescription::opaque(format)])
            .with_topology(PrimitiveTopology::Triangles)
            .with_rasterizer(RasterizerState {
                fill: FillMode::Solid,
                cull: CullMode::None,
                front_counter_clockwise: false,
            })
            .with_name("mip-attachment/left-half"),
            &mut roots,
        )
        .expect("left-half pipeline");

    let mut context = CommandContext::new(&device, CommandSync::new()).expect("context");
    context.begin(&device).expect("begin pass list");
    context
        .begin_render_pass(
            &device,
            &[ColorAttachment::new(&target)
                .with_mip(MIP)
                .with_clear(CLEAR)],
            None,
            None,
        )
        .expect("begin the mip-1 pass");
    context
        .set_pipeline(&pipeline, false)
        .expect("bind pipeline");
    context
        .draw_instanced(6, 1, 0, 0)
        .expect("draw the left half");
    context.end_render_pass().expect("end the mip-1 pass");
    let ticket = context.submit(&device).expect("submit the mip-1 pass");
    context
        .wait_for_fence(&device, ticket, Some(Duration::from_secs(5)))
        .expect("wait the mip-1 pass");

    let bytes = read_mip(&device, &mut context, &target);
    let left = pixel(&bytes, 4, MIP_SIDE / 2);
    let right = pixel(&bytes, MIP_SIDE - 4, MIP_SIDE / 2);
    let expected_fill = [
        (FILL[0] * 255.0).round() as u8,
        (FILL[1] * 255.0).round() as u8,
        (FILL[2] * 255.0).round() as u8,
        (FILL[3] * 255.0).round() as u8,
    ];
    let expected_clear = [
        (CLEAR[0] * 255.0).round() as u8,
        (CLEAR[1] * 255.0).round() as u8,
        (CLEAR[2] * 255.0).round() as u8,
        (CLEAR[3] * 255.0).round() as u8,
    ];
    assert_eq!(
        left, expected_fill,
        "the left half of mip 1 must be filled: the mip-level pass viewport must be {MIP_SIDE}x\
         {MIP_SIDE} (a base-size {BASE_SIDE}x{BASE_SIDE} viewport still fills these pixels, so the \
         right half is the discriminator)"
    );
    assert_eq!(
        right, expected_clear,
        "the right half of mip 1 must stay clear: with a base-size {BASE_SIDE}x{BASE_SIDE} viewport \
         the left-half quad covers viewport x 0..{MIP_SIDE} and paints ALL {MIP_SIDE} columns \
         (the pre-fix bug that made every mip != 0 store a zoomed-in quarter of its sprite)"
    );

    context.destroy(&device).expect("destroy the context");
    drain_validation(&device, validation_tail.as_mut());
    if validation_on {
        let counts = validation_tail.as_ref().map(ValidationTail::counts);
        let counts = counts.expect("validation tail");
        assert!(
            counts.is_clean(),
            "the mip-attachment pass made the validation session dirty: {}",
            counts.summary()
        );
    }
    if let Some(dred) = device.dred_summary() {
        assert!(
            dred.breadcrumbs.is_empty() && dred.page_fault.is_none(),
            "DRED recorded a device-removal breadcrumb: {}",
            dred.to_line()
        );
    }
    println!(
        "PASS: mip {MIP} of {BASE_SIDE}x{BASE_SIDE} rendered a left-half quad with the \
         {MIP_SIDE}x{MIP_SIDE} level viewport (left=filled right=clear), validation {}",
        if validation_on { "clean" } else { "off" }
    );
}
