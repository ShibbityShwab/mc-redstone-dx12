//! Leased GPU CPU-profile for the **per-draw** push+draw path used by the LOD scene.
//!
//! The LOD benchmark (`lod_enabled=1`, RT/FG/HDR off, `render_scale=100`, 1188 draws/frame,
//! async/bundle path idle) spends its Rust-vs-C++ gap in the serial
//! `pushDescriptors` + `drawIndexed` pair. This test records the same shape offscreen:
//! one CBV (a per-draw offset into a 256-byte-stride uniform ring) + one `VoxelLod` texture SRV
//! (the same atlas view every draw, exactly the LOD pipeline's binding table) followed by
//! `DrawIndexedInstanced`.
//!
//! It reports, in ns/draw:
//!
//! * `push + draw` — the frame's per-draw cost end to end at the GPU layer;
//! * `push` and `draw` separately;
//! * a CBV-only pipeline (no SRV table) so the SRV staging + table bind cost is the difference;
//! * the ring/heap micro-operations (`DrawHeap::reserve`, `DescriptorWriter::copy_from`,
//!   `transition_buffer`) in isolation.
//!
//! The image is also verified: every draw writes its own CBV value (tint = i/1187) and the
//! final 8x8 frame must be exactly the last draw's colour. A stale/incorrect CBV offset or a
//! mis-bound SRV table changes the pixel, so the profile doubles as a functional check of the
//! paths it measures.
//!
//! ```powershell
//! python factory/cli.py lease acquire --kind gpu --owner w5-draw-perf --ttl 1800 --json
//! $env:DX12_WORKSPACE = (Resolve-Path ..).Path
//! cd renderer
//! cargo test --release -p redstone-gpu --test draw_path_perf_gpu -- --ignored --nocapture
//! ```
//!
//! `cargo test --release` is required: a debug build's per-draw numbers are meaningless.
//! For the validation-clean variant set `DX12_DEBUG_LAYER=1` (timings are inflated by the
//! debug layer and the test then reports them without asserting a budget).

use std::ffi::c_void;
use std::sync::Arc;
use std::time::{Duration, Instant};

use redstone_gpu::cmd::{
    ColorAttachment, CommandContext, CommandSync, DepthAttachment, ValidationTail,
};
use redstone_gpu::contracts::BufferDescription;
use redstone_gpu::descriptor::{CbvSrvUavHeap, DescriptorWriter};
use redstone_gpu::pipeline::{
    BindingKind, ColorTargetDescription, CullMode, DepthConvention, DepthState, DrawBinding,
    DrawHeap, FillMode, GraphicsPipelineDesc, PipelineCache, PrimitiveTopology, RasterizerState,
    RootSignatureCache, ShaderBinding, VertexElement,
};
use redstone_gpu::resource::{
    Buffer, BufferUsage, ClearHint, MapAccess, Texture, TextureDescription, TextureUsage,
};
use redstone_gpu::{Device, GpuFormat, HeapSlot, PushTableLayout};

/// The measured frame: the LOD profile's draws/frame.
const DRAWS: usize = 1188;
/// Repeats per variant; the median round is reported (first round is warm-up).
const ROUNDS: usize = 12;
/// One 256-byte CBV slot per draw: the Java uniform ring is frame-sized, so every draw in the
/// frame uses a distinct offset (the LOD path's per-draw `DynamicTransforms` pattern).
const UNIFORM_RING_SLOTS: usize = DRAWS;
const CBV_STRIDE: u64 = 256;
const UNIFORM_BYTES: u64 = CBV_STRIDE * UNIFORM_RING_SLOTS as u64;
const TEX_SIDE: u32 = 8;
const READBACK_BYTES: u64 = TEX_SIDE as u64 * TEX_SIDE as u64 * 4;
/// The derived optimized clear value for an RGBA8 colour target (`ClearHint::COLOR_ZERO`).
/// Matching it keeps the validation layer warning-free (WARNING 820 otherwise).
const CLEAR: [f32; 4] = [0.0, 0.0, 0.0, 0.0];
const VERTEX_SHADER: &str = "\
cbuffer Params : register(b0) { float4 tint; };
struct VsIn { float3 position : POSITION; };
struct VsOut { float4 position : SV_Position; float tint : TINT; };
VsOut main(VsIn input) {
    VsOut output;
    output.position = float4(input.position.xy, 0.5f, 1.0f);
    output.tint = tint.x;
    return output;
}
";

const PIXEL_SHADER_LOD: &str = "\
Texture2D<float4> atlas : register(t0);
struct PsIn { float4 position : SV_Position; float tint : TINT; };
float4 main(PsIn input) : SV_Target {
    float4 texel = atlas.Load(int3(0, 0, 0));
    return float4(input.tint, texel.g, texel.b, texel.a);
}
";

/// The CBV-only pipeline's pixel shader: it must not statically reference `t0`, because that
/// pipeline's root signature has no SRV table.
const PIXEL_SHADER_SOLID: &str = "\
struct PsIn { float4 position : SV_Position; float tint : TINT; };
float4 main(PsIn input) : SV_Target {
    return float4(input.tint, input.tint, input.tint, 1.0f);
}
";

fn compile_shader(source: &str, target: &'static [u8]) -> Vec<u8> {
    use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
    use windows::Win32::Graphics::Direct3D::{ID3DBlob, ID3DInclude};
    use windows::core::PCSTR;

    const SOURCE_NAME: &[u8] = b"draw_path_perf_gpu.hlsl\0";
    const ENTRY: &[u8] = b"main\0";
    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    // SAFETY: `source` is a live UTF-8 slice (ASCII HLSL), the NUL-terminated strings outlive
    // the call, and the blobs are owned out parameters. No include handler is needed.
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

fn vertex_bytes() -> Vec<u8> {
    let mut bytes = Vec::with_capacity(3 * 12);
    for position in [[-1.0f32, -1.0, 0.0], [3.0, -1.0, 0.0], [-1.0, 3.0, 0.0]] {
        for component in position {
            bytes.extend_from_slice(&component.to_le_bytes());
        }
    }
    bytes
}

fn index_bytes() -> Vec<u8> {
    let mut bytes = Vec::with_capacity(6);
    for index in [0u16, 1, 2] {
        bytes.extend_from_slice(&index.to_le_bytes());
    }
    bytes
}

fn write_staging(staging: &mut Buffer, offset: u64, data: &[u8]) {
    let mut range = staging
        .map(MapAccess::Write, offset, data.len() as u64)
        .expect("map staging for write");
    range.as_mut_slice().copy_from_slice(data);
}

fn drain_validation(device: &Device, tail: Option<&mut ValidationTail>) {
    let samples = device.drain_info_queue();
    if let Some(tail) = tail {
        tail.note_infoqueue(samples.len());
        tail.drain();
    }
}

/// Median of the round samples, in ns/draw.
fn median_ns_per_draw(samples: &[u128]) -> f64 {
    let mut sorted = samples.to_vec();
    sorted.sort_unstable();
    let median = sorted[sorted.len() / 2];
    median as f64 / DRAWS as f64
}

/// Record one round (a fresh list + pass) and return the CPU time of `record`.
#[allow(clippy::too_many_arguments)]
fn timed_round(
    context: &mut CommandContext,
    device: &Device,
    target: &Texture,
    depth: &Texture,
    vertex_buffer: &Buffer,
    index_buffer: &Buffer,
    pipeline: &Arc<redstone_gpu::pipeline::GraphicsPipeline>,
    record: impl FnOnce(&mut CommandContext),
) -> u128 {
    context.begin(device).expect("begin list");
    context
        .begin_render_pass(
            device,
            &[ColorAttachment::new(target).with_clear(CLEAR)],
            Some(DepthAttachment::new(depth).with_clear(ClearHint::REVERSED_Z_FAR)),
            None,
        )
        .expect("begin pass");
    context
        .set_pipeline(pipeline, true)
        .expect("bind benchmark pipeline");
    context
        .set_vertex_buffer(0, vertex_buffer, 0)
        .expect("bind vertex buffer");
    context
        .set_index_buffer(index_buffer, false)
        .expect("bind index buffer");
    let started = Instant::now();
    record(context);
    let elapsed = started.elapsed().as_nanos();
    context.end_render_pass().expect("end pass");
    let ticket = context.submit(device).expect("submit round");
    context
        .wait_for_fence(device, ticket, Some(Duration::from_secs(5)))
        .expect("wait round");
    elapsed
}

#[test]
#[ignore = "creates a D3D12 device and submits GPU work; run under the factory GPU lease"]
fn lod_draw_shape_cpu_profile_and_image_are_clean() {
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

    // -- resources ----------------------------------------------------------------------
    let mut staging = Buffer::create(
        &device,
        BufferUsage::UPLOAD,
        BufferDescription::for_buffer(1, 1024).expect("staging desc"),
    )
    .expect("staging");
    write_staging(&mut staging, 0, &vertex_bytes());
    write_staging(&mut staging, 512, &index_bytes());
    // The sampled source's white texels: a buffer->texture copy, so the source never needs a
    // clear (a clear to white would be a WARNING 820 optimized-clear mismatch).
    write_staging(&mut staging, 768, &[0xFF; 256]);

    let vertex_buffer = Buffer::create(
        &device,
        BufferUsage::from_raw(BufferUsage::COPY),
        BufferDescription::for_buffer(12, 36).expect("vertex desc"),
    )
    .expect("vertex buffer");
    let index_buffer = Buffer::create(
        &device,
        BufferUsage::from_raw(BufferUsage::COPY),
        // 3 x u16 indices; the copy contract is 4-byte aligned, so the buffer is padded to 8 B.
        BufferDescription::for_buffer(2, 8).expect("index desc"),
    )
    .expect("index buffer");

    // The per-draw uniform ring: a DEFAULT-heap buffer whose 256 B slots carry tint = i/1187.
    let uniform = Buffer::create(
        &device,
        BufferUsage::from_raw(BufferUsage::COPY),
        BufferDescription::for_buffer(1, UNIFORM_BYTES).expect("uniform desc"),
    )
    .expect("uniform ring");
    // Three more CBV resources, so the terrain-shape variant transition-tracks four distinct
    // buffers like the client's DynamicTransforms/Projection/Fog/ChunkSection table.
    let uniform_b = Buffer::create(
        &device,
        BufferUsage::from_raw(BufferUsage::COPY),
        BufferDescription::for_buffer(1, UNIFORM_BYTES).expect("uniform b desc"),
    )
    .expect("uniform ring b");
    let uniform_c = Buffer::create(
        &device,
        BufferUsage::from_raw(BufferUsage::COPY),
        BufferDescription::for_buffer(1, UNIFORM_BYTES).expect("uniform c desc"),
    )
    .expect("uniform ring c");
    let uniform_d = Buffer::create(
        &device,
        BufferUsage::from_raw(BufferUsage::COPY),
        BufferDescription::for_buffer(1, UNIFORM_BYTES).expect("uniform d desc"),
    )
    .expect("uniform ring d");
    let mut uniform_staging = Buffer::create(
        &device,
        BufferUsage::UPLOAD,
        BufferDescription::for_buffer(1, UNIFORM_BYTES).expect("uniform staging desc"),
    )
    .expect("uniform staging");
    {
        let mut range = uniform_staging
            .map(MapAccess::Write, 0, UNIFORM_BYTES)
            .expect("map uniform staging");
        let bytes = range.as_mut_slice();
        for slot in 0..UNIFORM_RING_SLOTS {
            let tint = slot as f32 / (DRAWS - 1) as f32;
            let offset = slot * CBV_STRIDE as usize;
            bytes[offset..offset + 4].copy_from_slice(&tint.to_le_bytes());
            bytes[offset + 4..offset + 8].copy_from_slice(&0.0f32.to_le_bytes());
            bytes[offset + 8..offset + 12].copy_from_slice(&0.0f32.to_le_bytes());
            bytes[offset + 12..offset + 16].copy_from_slice(&1.0f32.to_le_bytes());
        }
    }

    let color_format = GpuFormat::try_new(6).expect("RGBA8_UNORM");
    let target = Texture::create(
        &device,
        &TextureDescription::texture_2d(color_format, TEX_SIDE, TEX_SIDE)
            .expect("color desc")
            .with_usage(TextureUsage::from_raw(
                TextureUsage::RENDER_TARGET.raw() | TextureUsage::COPY_SRC,
            ))
            .expect("color usage"),
    )
    .expect("color target");
    let depth = Texture::create(
        &device,
        &TextureDescription::texture_2d(
            GpuFormat::try_new(51).expect("D32_FLOAT"),
            TEX_SIDE,
            TEX_SIDE,
        )
        .expect("depth desc")
        .with_usage(TextureUsage::from_raw(TextureUsage::RENDER_ATTACHMENT))
        .expect("depth usage"),
    )
    .expect("depth target");
    // The sampled source must be a different resource from the colour attachment: a subresource
    // cannot be a bound RTV and an SRV at the same time.
    let source = Texture::create(
        &device,
        &TextureDescription::texture_2d(color_format, TEX_SIDE, TEX_SIDE)
            .expect("source desc")
            .with_usage(TextureUsage::from_raw(TextureUsage::RENDER_TARGET.raw()))
            .expect("source usage"),
    )
    .expect("sampled source");
    let mut readback = Buffer::create(
        &device,
        BufferUsage::READBACK,
        BufferDescription::for_buffer(1, READBACK_BYTES).expect("readback desc"),
    )
    .expect("readback");

    // The SRV: 8x8 sampled source, uploaded as (1, 1, 1, 1) before profiling.
    let mut view_heap = CbvSrvUavHeap::create_with_slots(&device, 8, true).expect("view heap");
    let view = view_heap
        .create_texture_srv(&device, &source, 0, 1)
        .expect("SRV view");
    let view_lightmap = view_heap
        .create_texture_srv(&device, &source, 0, 1)
        .expect("lightmap SRV view");
    let view_overlay = view_heap
        .create_texture_srv(&device, &source, 0, 1)
        .expect("overlay SRV view");

    // -- pipelines ----------------------------------------------------------------------
    let vertex_format = GpuFormat::try_new(46).expect("RGB32 ordinal");
    let depth_state = DepthState {
        format: GpuFormat::try_new(51).expect("D32_FLOAT"),
        write: true,
        compare: DepthConvention::COMPARE_ORDINAL,
    };
    let vs_bytecode = compile_shader(VERTEX_SHADER, b"vs_5_1\0");
    let base = GraphicsPipelineDesc::new(
        vs_bytecode.clone(),
        compile_shader(PIXEL_SHADER_LOD, b"ps_5_1\0"),
    )
    .with_color_targets(vec![ColorTargetDescription::opaque(color_format)])
    .with_depth(depth_state)
    .with_topology(PrimitiveTopology::Triangles)
    .with_vertex_elements(vec![VertexElement::new(0, 0, vertex_format, 0, "POSITION")])
    .with_rasterizer(RasterizerState {
        fill: FillMode::Solid,
        cull: CullMode::None,
        front_counter_clockwise: false,
    });
    let mut pipelines = PipelineCache::new();
    let mut roots = RootSignatureCache::new();
    let lod_pipeline = pipelines
        .get_or_create(
            &device,
            &base
                .clone()
                .with_bindings(vec![
                    ShaderBinding::new(BindingKind::ConstantBuffer, 0),
                    ShaderBinding::new(BindingKind::VoxelLod, 0),
                ])
                .with_name("draw-path-perf/lod-shape"),
            &mut roots,
        )
        .expect("LOD-shape pipeline");
    let cbv_pipeline = pipelines
        .get_or_create(
            &device,
            &GraphicsPipelineDesc::new(
                vs_bytecode,
                compile_shader(PIXEL_SHADER_SOLID, b"ps_5_1\0"),
            )
            .with_color_targets(vec![ColorTargetDescription::opaque(color_format)])
            .with_depth(depth_state)
            .with_topology(PrimitiveTopology::Triangles)
            .with_vertex_elements(vec![VertexElement::new(0, 0, vertex_format, 0, "POSITION")])
            .with_rasterizer(RasterizerState {
                fill: FillMode::Solid,
                cull: CullMode::None,
                front_counter_clockwise: false,
            })
            .with_bindings(vec![ShaderBinding::new(BindingKind::ConstantBuffer, 0)])
            .with_name("draw-path-perf/cbv-only"),
            &mut roots,
        )
        .expect("CBV-only pipeline");
    let terrain_pipeline = pipelines
        .get_or_create(
            &device,
            &base
                .clone()
                .with_bindings(vec![
                    ShaderBinding::new(BindingKind::ConstantBuffer, 0),
                    ShaderBinding::new(BindingKind::ConstantBuffer, 1),
                    ShaderBinding::new(BindingKind::ConstantBuffer, 2),
                    ShaderBinding::new(BindingKind::ConstantBuffer, 3),
                    ShaderBinding::new(BindingKind::VoxelLod, 0),
                    ShaderBinding::new(BindingKind::VoxelLod, 1),
                    ShaderBinding::new(BindingKind::VoxelLod, 2),
                ])
                .with_name("draw-path-perf/terrain-shape"),
            &mut roots,
        )
        .expect("terrain-shape pipeline");

    // -- upload geometry + the uniform ring ---------------------------------------------
    let draw_heap = Arc::new(DrawHeap::oracle(&device).expect("draw heap"));
    let mut context = CommandContext::new(&device, CommandSync::new()).expect("context");
    context.set_draw_heap(Arc::clone(&draw_heap));
    context.begin(&device).expect("begin upload list");
    context
        .copy_buffer_to_buffer(&staging, 0, &vertex_buffer, 0, 36)
        .expect("upload vertices");
    context
        .copy_buffer_to_buffer(&staging, 512, &index_buffer, 0, 8)
        .expect("upload indices");
    context
        .copy_buffer_to_buffer(&uniform_staging, 0, &uniform, 0, UNIFORM_BYTES)
        .expect("upload uniform ring");
    context
        .copy_buffer_to_texture(
            &device,
            &mut staging,
            768,
            TEX_SIDE,
            TEX_SIDE,
            &source,
            0,
            0,
            0,
            0,
            TEX_SIDE,
            TEX_SIDE,
        )
        .expect("upload the white sampled source");
    let ticket = context.submit(&device).expect("submit setup");
    context
        .wait_for_fence(&device, ticket, Some(Duration::from_secs(5)))
        .expect("wait setup");
    // Warm-up: one full round of each shape, so PSO/root-signature creation and the first
    // transition/barrier are outside the measured samples.
    let cbv_offset = |draw: usize| (draw % UNIFORM_RING_SLOTS) as u64 * CBV_STRIDE;
    let record_lod = |context: &mut CommandContext| {
        for draw in 0..DRAWS {
            let bindings = [
                DrawBinding::ConstantBuffer {
                    buffer: &uniform,
                    offset: cbv_offset(draw),
                },
                DrawBinding::Texture {
                    texture: &source,
                    view: &view,
                },
            ];
            context
                .push_descriptors(&device, &bindings)
                .expect("push LOD-shape descriptors");
            context.draw_indexed_instanced(3, 1, 0, 0, 0).expect("draw");
        }
    };
    let _ = timed_round(
        &mut context,
        &device,
        &target,
        &depth,
        &vertex_buffer,
        &index_buffer,
        &lod_pipeline,
        record_lod,
    );
    // -- measured variants ---------------------------------------------------------------
    let mut samples: Vec<u128> = Vec::with_capacity(ROUNDS);
    for _ in 0..ROUNDS {
        samples.push(timed_round(
            &mut context,
            &device,
            &target,
            &depth,
            &vertex_buffer,
            &index_buffer,
            &lod_pipeline,
            record_lod,
        ));
    }
    let lod_total = median_ns_per_draw(&samples);

    samples.clear();
    for _ in 0..ROUNDS {
        samples.push(timed_round(
            &mut context,
            &device,
            &target,
            &depth,
            &vertex_buffer,
            &index_buffer,
            &lod_pipeline,
            |context| {
                for draw in 0..DRAWS {
                    let bindings = [
                        DrawBinding::ConstantBuffer {
                            buffer: &uniform,
                            offset: cbv_offset(draw),
                        },
                        DrawBinding::Texture {
                            texture: &source,
                            view: &view,
                        },
                    ];
                    context
                        .push_descriptors(&device, &bindings)
                        .expect("push LOD-shape descriptors");
                }
            },
        ));
    }
    let push_only = median_ns_per_draw(&samples);

    samples.clear();
    for _ in 0..ROUNDS {
        samples.push(timed_round(
            &mut context,
            &device,
            &target,
            &depth,
            &vertex_buffer,
            &index_buffer,
            &lod_pipeline,
            |context| {
                // A draw-only round must still have a valid SRV table bound: an unset root
                // descriptor table is a GPU fault, not a measurement. Prime it once (the cost is
                // 1/1188 of the round and reported as part of "draw only").
                let bindings = [
                    DrawBinding::ConstantBuffer {
                        buffer: &uniform,
                        offset: cbv_offset(0),
                    },
                    DrawBinding::Texture {
                        texture: &source,
                        view: &view,
                    },
                ];
                context
                    .push_descriptors(&device, &bindings)
                    .expect("prime the descriptor table");
                for _ in 0..DRAWS {
                    context.draw_indexed_instanced(3, 1, 0, 0, 0).expect("draw");
                }
            },
        ));
    }
    let draw_only = median_ns_per_draw(&samples);

    samples.clear();
    for _ in 0..ROUNDS {
        samples.push(timed_round(
            &mut context,
            &device,
            &target,
            &depth,
            &vertex_buffer,
            &index_buffer,
            &cbv_pipeline,
            |context| {
                for draw in 0..DRAWS {
                    let bindings = [DrawBinding::ConstantBuffer {
                        buffer: &uniform,
                        offset: cbv_offset(draw),
                    }];
                    context
                        .push_descriptors(&device, &bindings)
                        .expect("push CBV-only descriptors");
                    context.draw_indexed_instanced(3, 1, 0, 0, 0).expect("draw");
                }
            },
        ));
    }
    let cbv_only_push_draw = median_ns_per_draw(&samples);

    samples.clear();
    for _ in 0..ROUNDS {
        samples.push(timed_round(
            &mut context,
            &device,
            &target,
            &depth,
            &vertex_buffer,
            &index_buffer,
            &terrain_pipeline,
            |context| {
                for draw in 0..DRAWS {
                    let bindings = [
                        DrawBinding::ConstantBuffer {
                            buffer: &uniform,
                            offset: cbv_offset(draw),
                        },
                        DrawBinding::ConstantBuffer {
                            buffer: &uniform_b,
                            offset: cbv_offset(draw),
                        },
                        DrawBinding::ConstantBuffer {
                            buffer: &uniform_c,
                            offset: cbv_offset(draw),
                        },
                        DrawBinding::ConstantBuffer {
                            buffer: &uniform_d,
                            offset: cbv_offset(draw),
                        },
                        DrawBinding::Texture {
                            texture: &source,
                            view: &view,
                        },
                        DrawBinding::Texture {
                            texture: &source,
                            view: &view_lightmap,
                        },
                        DrawBinding::Texture {
                            texture: &source,
                            view: &view_overlay,
                        },
                    ];
                    context
                        .push_descriptors(&device, &bindings)
                        .expect("push terrain-shape descriptors");
                    context.draw_indexed_instanced(3, 1, 0, 0, 0).expect("draw");
                }
            },
        ));
    }
    let terrain_push_draw = median_ns_per_draw(&samples);

    // -- ring/heap micro-operations ------------------------------------------------------
    let started = Instant::now();
    for _ in 0..DRAWS {
        let layout = PushTableLayout::new(1, 0, 0, 0).expect("layout");
        let _ = draw_heap.reserve(&layout).expect("reserve");
    }
    let reserve_ns = started.elapsed().as_nanos() as f64 / DRAWS as f64;

    let layout = PushTableLayout::new(1, 0, 0, 0).expect("layout");
    let copy_source = view.copy_source().expect("SRV mirror");
    let writer = DescriptorWriter::new(&device, draw_heap.descriptor_heap());
    let started = Instant::now();
    for _ in 0..DRAWS {
        let allocation = draw_heap.reserve(&layout).expect("reserve");
        let slot = allocation.slot(0).expect("slot");
        writer
            .copy_from(HeapSlot::new(slot), copy_source)
            .expect("copy SRV");
    }
    let copy_ns = started.elapsed().as_nanos() as f64 / DRAWS as f64;

    context.begin(&device).expect("begin transition probe");
    let started = Instant::now();
    for _ in 0..DRAWS {
        context
            .transition_buffer(&uniform, redstone_gpu::ResourceUse::VertexOrConstant)
            .expect("transition uniform");
    }
    let transition_ns = started.elapsed().as_nanos() as f64 / DRAWS as f64;
    let ticket = context.submit(&device).expect("submit transition probe");
    context
        .wait_for_fence(&device, ticket, Some(Duration::from_secs(5)))
        .expect("wait transition probe");

    // -- image verification -------------------------------------------------------------
    // Re-record the benchmark round, then read the final frame back. Every draw passes the
    // reversed-Z GREATER_EQUAL test at depth 0.5, so the last draw's CBV tint wins: slot 1187
    // is only ever written by an offset carried correctly through this frame's push.
    timed_round(
        &mut context,
        &device,
        &target,
        &depth,
        &vertex_buffer,
        &index_buffer,
        &lod_pipeline,
        record_lod,
    );
    context.begin(&device).expect("begin readback");
    context
        .copy_texture_to_buffer(&target, 0, 0, 0, 0, TEX_SIDE, TEX_SIDE, &readback, 0)
        .expect("read back the final frame");
    let ticket = context.submit(&device).expect("submit readback");
    context
        .wait_for_fence(&device, ticket, Some(Duration::from_secs(5)))
        .expect("wait readback");
    let pixels = {
        let range = readback
            .map(MapAccess::Read, 0, READBACK_BYTES)
            .expect("map readback");
        range.as_slice().to_vec()
    };
    // The final draw (1187/1187) writes tint 1.0 (red channel 255); the SRV source is white so
    // green/blue are 255 and alpha 255. A broken CBV offset or SRV table leaves a different
    // pixel here.
    let expected = [255u8, 255, 255, 255];
    let mut mismatches = 0usize;
    for texel in pixels.chunks_exact(4) {
        if texel != expected {
            mismatches += 1;
        }
    }
    assert_eq!(
        mismatches,
        0,
        "final frame is not the last draw's expected pixel: first 16 bytes {:?}, expected {expected:?} \
         (a stale CBV offset / mis-bound SRV table changes this image)",
        &pixels[..16.min(pixels.len())]
    );
    // -- validate -----------------------------------------------------------------------
    drain_validation(&device, validation_tail.as_mut());

    let validation_text = {
        let counts = validation_tail.as_ref().map(ValidationTail::counts);
        match &counts {
            Some(counts) if validation_on => {
                assert!(
                    counts.is_clean(),
                    "validation session dirty: {}",
                    counts.summary()
                );
                format!("validation=on clean=yes ({})", counts.summary())
            }
            _ => "validation=off (no InfoQueue; not asserted)".to_owned(),
        }
    };
    if let Some(dred) = device.dred_summary() {
        assert!(
            dred.breadcrumbs.is_empty() && dred.page_fault.is_none(),
            "DRED recorded a device-removal breadcrumb: {}",
            dred.to_line()
        );
    }

    println!(
        "LOD draw-shape CPU profile ({DRAWS} draws/round, median of {ROUNDS} rounds):\n  \
         push+draw LOD shape (CBV+SRV) = {lod_total:.2} ns/draw ({:.3} ms/frame)\n  \
         push only (CBV+SRV)           = {push_only:.2} ns/draw\n  \
         draw only                     = {draw_only:.2} ns/draw\n  \
         push+draw CBV only            = {cbv_only_push_draw:.2} ns/draw\n  \
         push+draw terrain (4 CBV+3 SRV) = {terrain_push_draw:.2} ns/draw\n  \
         SRV table cost (difference)   = {:.2} ns/draw\n  \
         micro: heap.reserve           = {reserve_ns:.2} ns\n  \
         micro: reserve+SRV copy       = {copy_ns:.2} ns (copy {:.2} ns)\n  \
         micro: transition_buffer      = {transition_ns:.2} ns\n  \
         image exact-match pixels      = {} / {}, {validation_text}",
        lod_total * DRAWS as f64 / 1.0e6,
        lod_total - cbv_only_push_draw,
        copy_ns - reserve_ns,
        pixels.len() / 4,
        (TEX_SIDE * TEX_SIDE) as usize,
    );
    assert_eq!(
        device.removed_reason(),
        0,
        "device removed during the draw-path profile"
    );
    context.destroy(&device).expect("destroy context");
}
