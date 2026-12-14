//! Leased GPU regression for the P33 parallel-bundle subsystem.
//!
//! Covers the four pieces a full-parity bundle path needs, offscreen and without Minecraft:
//!
//! 1. **Partitioned descriptor allocator**: one draw heap split into `(frameSlot, worker)`
//!    regions; bump allocation is monotonic, reset clears one section, `write_cbv` and
//!    `write_srv` write valid descriptors (the SRV stages from the CPU mirror, never the
//!    shader-visible heap — ERROR 654).
//! 2. **Bundle recorder + parent replay**: a known fullscreen red triangle is recorded into a
//!    D3D12 BUNDLE by a worker recorder, then replayed with `CommandContext::execute_bundle` on
//!    the parent list and read back — a missing/incorrect replay leaves black pixels.
//! 3. **Main command executor**: a four-slot `(allocator, DIRECT list)` ring with its own fence;
//!    barriers + an empty bundle replay, `end_frame` signals, `wait_frame` completes, and a
//!    second frame engages.
//! 4. **Fence manager**: a signal/wait/is-complete round trip and the Java callback contract.
//!
//! With `DX12_DEBUG_LAYER=1` the validation window must be clean; the device must not be removed
//! (DRED). The bundle's vertex/index buffers are transitioned through the parent tracker exactly
//! like `dx12AsyncPrepareCBVBuffers`/`dx12AsyncPrepareIndexBuffers` do before a replay.
//!
//! ```powershell
//! python factory/cli.py lease acquire --kind gpu --owner w6-parallel --ttl 900 --json
//! $env:DX12_WORKSPACE = (Resolve-Path ..).Path
//! $env:DX12_DEBUG_LAYER = "1"
//! cd renderer
//! cargo test -p redstone-gpu --test parallel_bundle_gpu -- --ignored --nocapture
//! ```

use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use redstone_gpu::cmd::{ColorAttachment, CommandContext, CommandSync, ValidationTail};
use redstone_gpu::contracts::BufferDescription;
use redstone_gpu::pipeline::{
    ColorTargetDescription, CullMode, DrawHeap, FillMode, GraphicsPipelineDesc, PipelineCache,
    PrimitiveTopology, RasterizerState, RootSignatureCache, VertexElement,
};
use redstone_gpu::resource::{
    Buffer, BufferUsage, MapAccess, Texture, TextureDescription, TextureUsage,
};
use redstone_gpu::{
    AsyncExecutor, AsyncFenceManager, BundlePool, Device, GpuFormat,
    PartitionedDescriptorAllocator, ResourceState, ResourceUse,
};

const WIDTH: u32 = 64;
const HEIGHT: u32 = 8;
const PIXEL_BYTES: usize = 4;
const READBACK_BYTES: usize = (WIDTH as usize) * (HEIGHT as usize) * PIXEL_BYTES;
const VERTEX_BYTES: usize = 3 * 8;
const INDEX_BYTES: usize = 8;
const STAGING_BYTES: u64 = 256;
const CBV_BYTES: u64 = 256;
const VERTEX_OFFSET: u64 = 0;
const INDEX_OFFSET: u64 = 32;
const CLEAR: [f32; 4] = [0.0, 0.0, 0.0, 0.0];
const RED: [u8; 4] = [255, 0, 0, 255];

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

    const SOURCE_NAME: &[u8] = b"parallel_bundle_gpu.hlsl\0";
    const ENTRY: &[u8] = b"main\0";
    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    // SAFETY: `source` is a live UTF-8 slice (ASCII HLSL), the NUL-terminated strings outlive the
    // call, and the blobs are owned out parameters. No include handler is needed.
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
            "{label}: pixel {index} is {pixel:?}, expected the bundle draw's red (a black pixel \
             means ExecuteBundle never ran)"
        );
    }
}

#[test]
#[ignore = "creates a D3D12 device and submits GPU work; run under the factory GPU lease"]
fn parallel_descriptor_fence_executor_and_bundle_are_validation_clean() {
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

    // -- 1) descriptor partition ----------------------------------------------------------
    let draw_heap = Arc::new(DrawHeap::oracle(&device).expect("draw heap"));
    let allocator =
        PartitionedDescriptorAllocator::new(Arc::clone(&draw_heap), 2).expect("partition");
    assert_eq!(allocator.frame_slots(), 4);
    assert_eq!(allocator.workers(), 2);
    assert_eq!(allocator.sync_reserve(), 131_072);
    assert_eq!(allocator.slots_per_region(), 12_288);
    let first = allocator.allocate(0, 0, 4).expect("slots");
    let second = allocator.allocate(0, 0, 2).expect("slots");
    assert_eq!(second, first + 4);
    assert_eq!(
        allocator.region_base(0, 1).expect("region 1"),
        131_072 + 12_288
    );
    allocator.reset_frame(0).expect("reset");
    assert_eq!(allocator.allocate(0, 0, 1).expect("reset slot"), first);
    assert_ne!(allocator.gpu_handle_u64(first).expect("gpu handle"), 0);

    // CBV writer: 256-byte aligned constant buffer view.
    let mut cbv_buffer = Buffer::create(
        &device,
        BufferUsage::UPLOAD,
        BufferDescription::for_buffer(1, CBV_BYTES).expect("cbv description"),
    )
    .expect("cbv buffer");
    write_staging(&mut cbv_buffer, 0, &[0xAB; 32]);
    allocator
        .write_cbv(&device, first, &cbv_buffer, 0, CBV_BYTES)
        .expect("write CBV");

    // SRV writer: the copy must stage from a CPU-readable mirror.
    let format = GpuFormat::try_new(6).expect("RGBA8_UNORM ordinal");
    let texture_description = TextureDescription::texture_2d(format, WIDTH, HEIGHT)
        .expect("texture description")
        .with_usage(TextureUsage::from_raw(
            TextureUsage::RENDER_TARGET.raw() | TextureUsage::COPY_SRC,
        ))
        .expect("texture usage");
    let target = Texture::create(&device, &texture_description).expect("render target");
    let mut view_heap =
        redstone_gpu::descriptor::CbvSrvUavHeap::create_with_slots(&device, 8, true)
            .expect("view heap");
    let view = view_heap
        .create_texture_srv(&device, &target, 0, 1)
        .expect("srv view");
    allocator
        .write_srv(&device, second, &view)
        .expect("write SRV from the CPU mirror");
    assert!(
        view.copy_source().is_some(),
        "the test view heap needs a mirror for the SRV copy"
    );

    // -- geometry + pipeline --------------------------------------------------------------
    let mut staging = Buffer::create(
        &device,
        BufferUsage::UPLOAD,
        BufferDescription::for_buffer(1, STAGING_BYTES).expect("staging description"),
    )
    .expect("staging buffer");
    write_staging(&mut staging, VERTEX_OFFSET, &vertex_bytes());
    write_staging(&mut staging, INDEX_OFFSET, &index_bytes());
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
    let mut readback = Buffer::create(
        &device,
        BufferUsage::READBACK,
        BufferDescription::for_buffer(1, READBACK_BYTES as u64).expect("readback description"),
    )
    .expect("readback buffer");

    let mut pipelines = PipelineCache::new();
    let mut roots = RootSignatureCache::new();
    let vertex_format = GpuFormat::try_new(45).expect("RG32_FLOAT ordinal");
    let descriptor = GraphicsPipelineDesc::new(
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
    .with_name("parallel-bundle-gpu-test");
    let pipeline = pipelines
        .get_or_create(&device, &descriptor, &mut roots)
        .expect("graphics pipeline");

    let mut context = CommandContext::new(&device, CommandSync::new()).expect("command context");
    // The bundle binds this heap inside `begin`; the parent list must bind the *same* heap
    // (debug-layer ERROR 693 otherwise).
    context.set_draw_heap(Arc::clone(&draw_heap));
    // Upload the geometry first; `end` restores the buffers to COMMON.
    context.begin(&device).expect("begin upload list");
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
    let ticket = context.submit(&device).expect("submit upload");
    context
        .wait_for_fence(&device, ticket, None)
        .expect("wait upload");

    // -- 2) bundle recorder + parent replay ----------------------------------------------
    let pool = BundlePool::create(&device, draw_heap.raw(), 1).expect("bundle pool");
    let bundle = pool
        .with_recorder(0, |recorder| -> Result<_, redstone_gpu::BundleError> {
            recorder.begin(0, 1)?;
            recorder.set_pipeline_state(&pipeline, false)?;
            recorder.set_vertex_buffer(0, &vertex_buffer, 0, 8)?;
            recorder.set_index_buffer(&index_buffer, 0)?;
            recorder.draw_indexed(3, 1, 0, 0, 0)?;
            assert_eq!(recorder.stats().draw_calls, 1);
            recorder.end()
        })
        .expect("pool worker")
        .expect("recorder result");
    // Parent list: bind the pass, prepare the buffer states the bundle cannot barrier, replay.
    context.begin(&device).expect("begin parent list");
    context
        .transition_buffer(&vertex_buffer, ResourceUse::VertexOrConstant)
        .expect("prepare vertex buffer");
    context
        .transition_buffer(&index_buffer, ResourceUse::Index)
        .expect("prepare index buffer");
    context
        .begin_render_pass(
            &device,
            &[ColorAttachment::new(&target).with_clear(CLEAR)],
            None,
            None,
        )
        .expect("begin pass");
    context
        .execute_bundle(&bundle)
        .expect("execute the recorded bundle");
    context.end_render_pass().expect("end pass");
    context
        .copy_texture_to_buffer(&target, 0, 0, 0, 0, WIDTH, HEIGHT, &readback, 0)
        .expect("read back the bundle draw");
    let ticket = context.submit(&device).expect("submit parent list");
    context
        .wait_for_fence(&device, ticket, None)
        .expect("wait parent list");
    drain_validation(&device, validation_tail.as_mut());
    assert_red("bundle replay", &read_pixels(&mut readback));

    // -- 3) executor life cycle ----------------------------------------------------------
    let mut executor = AsyncExecutor::create(&device, draw_heap.raw()).expect("executor");
    assert!(!executor.is_frame_in_progress());
    assert!(executor.try_begin_frame().expect("begin executor frame 1"));
    assert!(executor.is_frame_in_progress());
    executor
        .add_transition(
            target.raw(),
            ResourceState::COMMON.bits(),
            ResourceState::RENDER_TARGET.bits(),
        )
        .expect("executor transition");
    let empty = pool
        .with_recorder(0, |recorder| -> Result<_, redstone_gpu::BundleError> {
            recorder.begin(2, 2)?;
            recorder.end()
        })
        .expect("pool worker")
        .expect("recorder result");
    executor.add_bundle(&empty).expect("executor add bundle");
    let value = executor.end_frame().expect("executor end frame");
    assert_ne!(value, 0);
    assert_eq!(executor.last_fence_value(), value);
    assert!(
        executor.wait_frame(value, 5_000),
        "the executor fence must complete"
    );
    // A second frame engages with the slot rotation and restores the target to COMMON.
    assert!(executor.try_begin_frame().expect("begin executor frame 2"));
    executor
        .add_transition(
            target.raw(),
            ResourceState::RENDER_TARGET.bits(),
            ResourceState::COMMON.bits(),
        )
        .expect("executor restore transition");
    let value2 = executor.end_frame().expect("executor end frame 2");
    assert!(value2 > value);
    assert!(executor.wait_frame(value2, 5_000));
    let stats = executor.stats();
    assert_eq!(stats.frames_submitted, 2);
    assert_eq!(stats.bundles_executed, 1);
    assert_eq!(stats.barriers_executed, 2);
    drop(executor);

    // -- 4) fence manager round trip ------------------------------------------------------
    let mut fence = AsyncFenceManager::create(&device, device.queue()).expect("fence manager");
    assert!(fence.signal(7).is_ok(), "signal the manager's own fence");
    assert!(fence.wait(7, 5_000), "the signalled value completes");
    assert!(fence.is_complete(7));
    let fired = Arc::new(AtomicU64::new(0));
    let fired_for_callback = Arc::clone(&fired);
    assert!(fence.register_callback(
        7,
        0,
        Box::new(move |value, success| {
            assert_eq!(value, 7);
            assert!(success);
            fired_for_callback.fetch_add(1, Ordering::SeqCst);
        })
    ));
    fence.shutdown();
    drop(fence);
    assert_eq!(
        fired.load(Ordering::SeqCst),
        1,
        "an already-complete callback fires immediately"
    );

    // -- teardown ------------------------------------------------------------------------
    context
        .destroy(&device)
        .expect("destroy the command context");
    drop(pool);
    drop(allocator);
    drop(view_heap);
    assert_eq!(device.removed_reason(), 0, "device removed");
    drain_validation(&device, validation_tail.as_mut());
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
    if let Some(dred) = device.dred_summary() {
        assert!(
            dred.breadcrumbs.is_empty() && dred.page_fault.is_none(),
            "DRED recorded a device-removal breadcrumb: {}",
            dred.to_line()
        );
    }
    println!(
        "PASS: descriptor partition (4x2, 12288 slots/region), bundle replay rendered {} red \
         pixels of {WIDTH}x{HEIGHT}, executor frames=2 bundles=1 barriers=2, fence value 7 \
         completed; {validation_text}",
        WIDTH * HEIGHT
    );
}
