//! Leased GPU probe for the W4.8 hand denoiser: both real compute passes on a synthetic but fully
//! consistent 128x128 frame.
//!
//! The visibility mask is a vertical penumbra: 0 in the left shadow band, 1 in the right lit band,
//! and `0.5 ± deterministic noise` in the middle 32-column "shadow" band. The depth is a constant
//! plane, so the cross-bilateral is allowed to average inside its surface (the documented behaviour:
//! the edge we soften lives inside one surface) and every weight is 1.
//!
//! Assertions:
//!
//! * the penumbra's standard deviation drops from the raw mask to the filtered output;
//! * the fully shadowed and fully lit bands keep their means (no smearing across a surface edge
//!   that is not there);
//! * a forced reset makes the first frame equal the spatial-only result (history bypassed) and the
//!   following frames converge (successive-frame delta falls, variance approaches the steady state);
//! * the raw-depth guide fallback (no G-buffer) still runs, and a non-R16F output is rejected;
//! * validation/DRED stay clean.
//!
//! ```powershell
//! python factory/cli.py lease acquire --kind gpu --owner w4-hand --ttl 1800 --json
//! $env:DX12_DEBUG_LAYER = "1"; $env:DX12_DRED = "1"
//! $env:DX12_WORKSPACE = (Resolve-Path ..).Path
//! cargo test -p redstone-rt --test hand_denoise_gpu -- --ignored --nocapture
//! ```

use redstone_gpu::Device;
use redstone_gpu::cmd::{CommandContext, CommandSync, ValidationTail};
use redstone_gpu::contracts::BufferDescription;
use redstone_gpu::resource::{
    Buffer, BufferUsage, MapAccess, Texture, TextureDescription, TextureUsage,
};
use redstone_gpu::{DeviceConfig, GpuFormat};
use redstone_rt::gbuffer::CAMERA_BLOCK_FLOATS;
use redstone_rt::hand_denoise::{HandCamera, HandDenoiseRuntime};
use redstone_rt::stats;

const GRID: u32 = 128;
/// Shadow columns `[0, SHADOW_END)`, penumbra `[SHADOW_END, LIT_START)`, lit `[LIT_START, GRID)`.
const SHADOW_END: u32 = 32;
const LIT_START: u32 = 64;

fn flag(name: &str) -> bool {
    std::env::var(name).is_ok_and(|value| value == "1")
}

fn f32_to_half(value: f32) -> u16 {
    let bits = value.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exponent = ((bits >> 23) & 0xFF) as i32 - 127 + 15;
    if exponent <= 0 {
        return sign;
    }
    if exponent >= 31 {
        return sign | 0x7C00;
    }
    sign | ((exponent as u16) << 10) | ((bits >> 13) as u16 & 0x03FF)
}

/// The Java 86-float block: only `InvVP`/`PrevVP` matter to the hand denoiser, and an orthographic
/// pair makes the depth-plane reprojection exact (zero motion at rest).
fn hand_camera() -> HandCamera {
    let view_proj: [f32; 16] = [
        1.0 / 8.0,
        0.0,
        0.0,
        0.0,
        0.0,
        1.0 / 8.0,
        0.0,
        0.0,
        0.0,
        0.0,
        1.0 / 100.0,
        0.0,
        0.0,
        0.0,
        0.5,
        1.0,
    ];
    let inv_view_proj: [f32; 16] = [
        8.0, 0.0, 0.0, 0.0, 0.0, 8.0, 0.0, 0.0, 0.0, 0.0, 100.0, 0.0, 0.0, 0.0, -50.0, 1.0,
    ];
    let mut block = [0.0f32; CAMERA_BLOCK_FLOATS];
    block[0..16].copy_from_slice(&view_proj);
    block[16..32].copy_from_slice(&inv_view_proj);
    block[32..48].copy_from_slice(&view_proj);
    let block = redstone_rt::gbuffer::CameraBlock::parse(&block).expect("finite camera block");
    HandCamera::from_block(&block)
}

/// Deterministic noise in `[-1, 1]` (an LCG; the point is a fixed pattern, not statistical quality).
fn noise(mut state: u32) -> f32 {
    state ^= state << 13;
    state ^= state >> 17;
    state ^= state << 5;
    (state as f32 / u32::MAX as f32) * 2.0 - 1.0
}

/// The synthetic visibility mask.
fn mask_values() -> Vec<f32> {
    let mut values = Vec::with_capacity((GRID * GRID) as usize);
    for y in 0..GRID {
        for x in 0..GRID {
            let value = if x < SHADOW_END {
                0.0
            } else if x >= LIT_START {
                1.0
            } else {
                (0.5 + 0.35 * noise((y * GRID + x).wrapping_mul(747_796_405).wrapping_add(1)))
                    .clamp(0.0, 1.0)
            };
            values.push(value);
        }
    }
    values
}

fn upload_r32(
    device: &Device,
    context: &mut CommandContext,
    values: &[f32],
) -> Result<(Texture, Buffer), Box<dyn std::error::Error>> {
    let texture = Texture::create(
        device,
        &TextureDescription::texture_2d(GpuFormat::try_new(44)?, GRID, GRID)?
            .with_usage(TextureUsage::from_raw(TextureUsage::TEXTURE_BINDING))?,
    )?;
    let pitch = (u64::from(GRID) * 4 + 255) & !255;
    let bytes = pitch * u64::from(GRID);
    let mut source = Buffer::create(
        device,
        BufferUsage::UPLOAD,
        BufferDescription::for_buffer(4, bytes)?,
    )?;
    {
        let mut mapped = source.map(MapAccess::Write, 0, bytes)?;
        let data = mapped.as_mut_slice();
        data.fill(0);
        for y in 0..GRID as usize {
            for x in 0..GRID as usize {
                let offset = y * pitch as usize + x * 4;
                data[offset..offset + 4]
                    .copy_from_slice(&values[y * GRID as usize + x].to_le_bytes());
            }
        }
    }
    source.unmap();
    context.copy_buffer_to_texture(
        device,
        &mut source,
        0,
        GRID,
        GRID,
        &texture,
        0,
        0,
        0,
        0,
        GRID,
        GRID,
    )?;
    Ok((texture, source))
}

fn upload_rgba16f(
    device: &Device,
    context: &mut CommandContext,
    values: &[[f32; 4]],
) -> Result<(Texture, Buffer), Box<dyn std::error::Error>> {
    let texture = Texture::create(
        device,
        &TextureDescription::texture_2d(
            GpuFormat::try_new(redstone_rt::stats::RGBA16F_ORDINAL)?,
            GRID,
            GRID,
        )?
        .with_usage(TextureUsage::from_raw(
            TextureUsage::TEXTURE_BINDING | TextureUsage::UAV,
        ))?,
    )?;
    let pitch = (u64::from(GRID) * 8 + 255) & !255;
    let bytes = pitch * u64::from(GRID);
    let mut source = Buffer::create(
        device,
        BufferUsage::UPLOAD,
        BufferDescription::for_buffer(4, bytes)?,
    )?;
    {
        let mut mapped = source.map(MapAccess::Write, 0, bytes)?;
        let data = mapped.as_mut_slice();
        data.fill(0);
        for y in 0..GRID as usize {
            for x in 0..GRID as usize {
                let offset = y * pitch as usize + x * 8;
                for (channel, value) in values[y * GRID as usize + x].iter().copied().enumerate() {
                    data[offset + channel * 2..offset + channel * 2 + 2]
                        .copy_from_slice(&f32_to_half(value).to_le_bytes());
                }
            }
        }
    }
    source.unmap();
    context.copy_buffer_to_texture(
        device,
        &mut source,
        0,
        GRID,
        GRID,
        &texture,
        0,
        0,
        0,
        0,
        GRID,
        GRID,
    )?;
    Ok((texture, source))
}

/// The Java hand target: R16_FLOAT with UAV + sampleable, exactly what `ensureHandTargets` allocates.
fn hand_target(device: &Device) -> Result<Texture, Box<dyn std::error::Error>> {
    Ok(Texture::create(
        device,
        &TextureDescription::texture_2d(GpuFormat::try_new(40)?, GRID, GRID)?.with_usage(
            TextureUsage::from_raw(TextureUsage::TEXTURE_BINDING | TextureUsage::UAV),
        )?,
    )?)
}

fn read_output(device: &Device, output: &Texture) -> Vec<f32> {
    stats::read_image(device, output)
        .expect("output readback")
        .pixels
        .iter()
        .map(|pixel| pixel[0])
        .collect()
}

/// Mean and standard deviation inside `x in [lo, hi)` over the rows away from the frame edge.
fn region_stats(values: &[f32], lo: u32, hi: u32) -> (f64, f64) {
    let mut sum = 0.0f64;
    let mut sum_sq = 0.0f64;
    let mut count = 0u64;
    for y in 8..GRID - 8 {
        for x in lo..hi {
            let value = f64::from(values[(y * GRID + x) as usize]);
            sum += value;
            sum_sq += value * value;
            count += 1;
        }
    }
    let n = count as f64;
    let mean = sum / n;
    let variance = (sum_sq / n - mean * mean).max(0.0);
    (mean, variance.sqrt())
}

fn validate(
    device: &Device,
    validation: &mut Option<ValidationTail>,
    debug_layer: bool,
    what: &str,
) {
    let samples = device.drain_info_queue();
    if let Some(tail) = validation.as_mut() {
        tail.note_infoqueue(samples.len());
        tail.drain();
        let counts = tail.counts();
        for message in tail.messages() {
            println!("validation: {}", message.summary());
        }
        assert!(
            counts.is_clean(),
            "{what} validation dirty: {}",
            counts.summary()
        );
        println!("validation: {} clean=true", counts.summary());
    } else {
        assert!(!debug_layer, "DX12_DEBUG_LAYER=1 must open the sink");
        println!("validation: sink unavailable (debug layer off)");
    }
    if device.dred_armed() {
        if let Some(summary) = device.dred_summary() {
            assert!(summary.breadcrumbs.is_empty(), "DRED breadcrumbs");
            assert!(summary.page_fault.is_none(), "DRED page fault");
            println!("dred: armed breadcrumbs=0 pagefault=none");
        }
    } else {
        println!("dred: not armed (DX12_DRED unset)");
    }
    assert_eq!(device.removed_reason(), 0, "{what}: device removed");
}

#[test]
#[ignore = "GPU lease required: dispatches the W4.8 spatial+temporal passes and measures variance"]
fn hand_denoise_reduces_penumbra_variance_and_resets() {
    let debug_layer = flag("DX12_DEBUG_LAYER");
    let device = Device::create(DeviceConfig::from_env()).expect("D3D12 device");
    println!(
        "adapter: {}",
        redstone_gpu::DeviceCaps::summary(device.caps())
    );
    let mut validation = ValidationTail::open();
    if debug_layer {
        assert!(
            validation.is_some(),
            "DX12_DEBUG_LAYER=1 must open the sink"
        );
    }

    let raw = mask_values();
    let (raw_mean, raw_std) = region_stats(&raw, SHADOW_END, LIT_START);
    let (shadow_mean, _) = region_stats(&raw, 8, SHADOW_END - 8);
    let (lit_mean, _) = region_stats(&raw, LIT_START + 8, GRID - 8);
    println!(
        "raw: penumbra mean={raw_mean:.3} std={raw_std:.3} shadow={shadow_mean:.3} lit={lit_mean:.3}"
    );

    let mut context = CommandContext::new(&device, CommandSync::new()).expect("context");
    context.begin(&device).expect("begin uploads");
    let (visibility, visibility_source) = upload_rgba16f(
        &device,
        &mut context,
        &raw.iter()
            .map(|value| [*value, 0.0, 0.0, 1.0])
            .collect::<Vec<_>>(),
    )
    .expect("visibility");
    let depth_values = vec![0.5f32; (GRID * GRID) as usize];
    let (depth, depth_source) = upload_r32(&device, &mut context, &depth_values).expect("depth");
    // Constant +Z normal in the guide's octahedral [0,1] encoding: (0.5, 0.5).
    let normals = vec![[0.5f32, 0.5, 0.0, 0.0]; (GRID * GRID) as usize];
    let (normals_texture, normals_source) =
        upload_rgba16f(&device, &mut context, &normals).expect("normals");
    let output = hand_target(&device).expect("hand target");
    let ticket = context.submit(&device).expect("submit uploads");
    context
        .wait_for_fence(&device, ticket, None)
        .expect("upload fence");
    drop((visibility_source, depth_source, normals_source));

    let camera = hand_camera();
    let mut runtime = HandDenoiseRuntime::new();
    runtime.configure(true, 60);
    assert_eq!(runtime.config().radius(), 1);

    let run = |runtime: &mut HandDenoiseRuntime, context: &mut CommandContext, label: &str| {
        context.begin(&device).expect("begin denoise");
        runtime
            .dispatch(
                &device,
                context,
                &visibility,
                &output,
                Some(&depth),
                None,
                Some(&normals_texture),
                &camera,
                GRID,
                GRID,
            )
            .unwrap_or_else(|error| panic!("{label}: {error}"));
        let ticket = context.submit(&device).expect("submit denoise");
        context
            .wait_for_fence(&device, ticket, None)
            .expect("denoise fence");
    };

    // Warm up the temporal accumulation (the history starts reset on frame 1).
    for _ in 0..8 {
        run(&mut runtime, &mut context, "warmup");
    }
    let filtered = read_output(&device, &output);
    let (filtered_mean, filtered_std) = region_stats(&filtered, SHADOW_END, LIT_START);
    let (shadow_after, _) = region_stats(&filtered, 8, SHADOW_END - 8);
    let (lit_after, _) = region_stats(&filtered, LIT_START + 8, GRID - 8);
    println!(
        "filtered: penumbra mean={filtered_mean:.3} std={filtered_std:.3} shadow={shadow_after:.3} \
         lit={lit_after:.3} (raw std={raw_std:.3})"
    );
    assert!(
        filtered_std < raw_std * 0.6,
        "penumbra std {filtered_std:.3} did not drop from raw {raw_std:.3}"
    );
    assert!(
        (filtered_mean - raw_mean).abs() < 0.05,
        "penumbra mean drifted {filtered_mean:.3} vs {raw_mean:.3}"
    );
    assert!(
        shadow_after < 0.05,
        "shadow band leaked to {shadow_after:.3}"
    );
    assert!(lit_after > 0.95, "lit band lost to {lit_after:.3}");

    // -- reset: the first frame bypasses history and equals the spatial result -----------------
    runtime.configure(false, 60);
    runtime.configure(true, 60);
    run(&mut runtime, &mut context, "reset frame");
    let first = read_output(&device, &output);
    let spatial = stats::read_image(&device, runtime.spatial_texture().expect("spatial target"))
        .expect("spatial readback")
        .pixels
        .iter()
        .map(|pixel| pixel[0])
        .collect::<Vec<_>>();
    let max_reset_error = first
        .iter()
        .zip(&spatial)
        .map(|(a, b)| (a - b).abs())
        .fold(0.0f32, f32::max);
    let (worst_index, _) = first
        .iter()
        .zip(&spatial)
        .enumerate()
        .max_by(|(_, (a, b)), (_, (c, d))| {
            (*a - *b)
                .abs()
                .partial_cmp(&(*c - *d).abs())
                .expect("finite")
        })
        .expect("non-empty");
    let worst_x = worst_index as u32 % GRID;
    let worst_y = worst_index as u32 / GRID;
    println!(
        "reset: max |temporal - spatial| = {max_reset_error:.6} at ({worst_x},{worst_y}) \
         temporal={:.6} spatial={:.6}",
        first[worst_index], spatial[worst_index]
    );
    assert!(
        max_reset_error < 1e-3,
        "the reset frame must equal the spatial-only result, got {max_reset_error}"
    );
    // The reset frame bypassed the history; the static input's spatial result is its fixed point,
    // so the chain must re-converge to it immediately and then stay there.
    let mean_distance = |values: &[f32]| {
        values
            .iter()
            .zip(&spatial)
            .map(|(value, spatial)| (value - spatial).abs())
            .sum::<f32>()
            / spatial.len() as f32
    };
    let mut post = Vec::new();
    for _ in 0..8 {
        run(&mut runtime, &mut context, "post-reset");
        post.push(read_output(&device, &output));
    }
    let first_distance = mean_distance(&post[0]);
    let last_distance = mean_distance(&post[7]);
    let frame_delta = post[6]
        .iter()
        .zip(&post[7])
        .map(|(a, b)| (a - b).abs())
        .sum::<f32>()
        / post[7].len() as f32;
    println!(
        "reset convergence: |frame1 - spatial|={first_distance:.5} \
         |frame8 - spatial|={last_distance:.5} |frame8 - frame7|={frame_delta:.5}"
    );
    assert!(
        first_distance < 0.02,
        "the history must re-seed from the spatial result in one frame, distance {first_distance}"
    );
    assert!(
        last_distance < 0.02,
        "the chain must stay at the static spatial fixed point, distance {last_distance}"
    );
    assert!(
        frame_delta < 0.01,
        "the post-reset output must be stable, delta {frame_delta}"
    );
    assert_eq!(runtime.history().resets(), 2, "first frame + forced reset");

    // -- fallbacks and rejections -------------------------------------------------------------
    context.begin(&device).expect("begin fallback");
    let mut fallback = HandDenoiseRuntime::new();
    fallback.configure(true, 60);
    fallback
        .dispatch(
            &device,
            &mut context,
            &visibility,
            &output,
            Some(&depth),
            None,
            None,
            &camera,
            GRID,
            GRID,
        )
        .expect("raw-depth fallback");
    let handle = context.submit(&device).expect("submit fallback");
    context
        .wait_for_fence(&device, handle, None)
        .expect("fallback fence");
    let fallback_output = read_output(&device, &output);
    let (fallback_mean, fallback_std) = region_stats(&fallback_output, SHADOW_END, LIT_START);
    println!("raw-depth fallback: penumbra mean={fallback_mean:.3} std={fallback_std:.3}");
    assert!(fallback_std < raw_std, "fallback must still filter");

    context.begin(&device).expect("begin guideless");
    let mut guideless = HandDenoiseRuntime::new();
    guideless.configure(true, 60);
    guideless
        .dispatch(
            &device,
            &mut context,
            &visibility,
            &output,
            None,
            None,
            None,
            &camera,
            GRID,
            GRID,
        )
        .expect("guideless fallback");
    let handle = context.submit(&device).expect("submit guideless");
    context
        .wait_for_fence(&device, handle, None)
        .expect("guideless fence");

    let wrong = Texture::create(
        &device,
        &TextureDescription::texture_2d(
            GpuFormat::try_new(redstone_rt::stats::RGBA16F_ORDINAL).expect("RGBA16F"),
            GRID,
            GRID,
        )
        .expect("wrong-format description")
        .with_usage(TextureUsage::from_raw(
            TextureUsage::TEXTURE_BINDING | TextureUsage::UAV,
        ))
        .expect("wrong-format usage"),
    )
    .expect("wrong-format target");
    context.begin(&device).expect("begin rejection");
    let rejection = runtime.dispatch(
        &device,
        &mut context,
        &visibility,
        &wrong,
        Some(&depth),
        None,
        Some(&normals_texture),
        &camera,
        GRID,
        GRID,
    );
    assert!(
        rejection.is_err(),
        "an RGBA16F hand target must be rejected"
    );
    let _ = context.destroy(&device);

    let log = std::fs::read_to_string(redstone_diag::log_path()).unwrap_or_default();
    for needle in [
        "[rt-compute] pipeline ready: shader=rt_hand_denoise_spatial target=cs_6_0 entry=CSMain",
        "[rt-compute] pipeline ready: shader=rt_hand_denoise_temporal target=cs_6_0 entry=CSMain",
        "[rt-hand] first hand denoise dispatch: 128x128",
        "guide=2(raw-depth+normals) depth=REAL mv=DERIVED",
        "guide=1(raw-depth) depth=REAL mv=DERIVED",
        "guide=0(none) depth=MISSING mv=NONE",
    ] {
        assert!(log.contains(needle), "dll-diag.log is missing {needle:?}");
    }

    validate(&device, &mut validation, debug_layer, "hand-denoise");
}
