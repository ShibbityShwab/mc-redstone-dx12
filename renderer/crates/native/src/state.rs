//! Process-wide JNI session and typed resource-handle registry (W3 JNI bridge).
//!
//! The frozen C++ DLL kept one `gCtx` (device, queue, fence, descriptor heaps) and handed Java
//! raw `Dx12Object*` pointers as `jlong` handles with no kind, lifetime or generation check
//! (`native/src/jni_bridge.cpp:13-20`; `renderer/docs/PORTING-MANIFEST-support.md` §3). This
//! module is the Rust replacement for that contract:
//!
//! * one [`Session`] per process, created by the first export that needs it and kept in
//!   [`BRIDGE`] behind a mutex — the manifest's "one `Device` per process" singleton
//!   (`renderer/docs/DEVICE.md` §8);
//! * typed handles: a `jlong` is `(generation << 32) | (slot + 1)`, `0` still means "no object",
//!   and every export validates the slot, the generation and the object kind before using it.
//!   A destroyed handle can never alias a later object in the same slot;
//! * fallible operations return a typed [`BridgeError`] that the JNI layer turns into a Java
//!   `IllegalStateException` (the frozen `throwJava` behaviour); destruction and unmap are
//!   best-effort and never throw, because Java's `close()` paths must stay exception-free.
//!
//! The session owns the W2 [`Device`] (which owns the direct queue and queue fence), the
//! shader-visible CBV/SRV/UAV heap and the sampler heap, plus the process-wide
//! [`CommandSync`] and deferred-delete queue the command layer shares. Command encoders are a
//! second generation-checked registry of [`CommandEncoder`] entries, each a W2
//! [`CommandContext`] (three allocator/list ring slots, one recording list open at a time).
//! A third registry holds the W2 [`Surface`]s (`dx12CreateSurface` … `dx12DestroySurface`): the
//! HWND-bound swapchain, its persistent back-buffer RTVs and the acquire/present state machine.
//! The back buffer is a bare `ID3D12Resource`, so the clear/copy/readback recording lives in
//! [`crate::surface_raw`] and the size/format-mismatch fullscreen sampling blit (the
//! `render_scale != 100` present path) lives in [`crate::blit`]. The RTV/DSV/draw heaps for
//! textures belong to the W2 pipeline layer (`renderer/docs/RESOURCES.md` §6) and are still not
//! created here.
//!
//! Deviations from the oracle are documented in `renderer/docs/JNI-BRIDGE.md`: the JNI
//! `createBuffer` carries no stride, so the bridge declares stride 1 (`BRIDGE_BUFFER_STRIDE`),
//! an out-of-range texture-view mip request is clamped at the boundary instead of reaching
//! the strict [`TextureView`] constructor, and destroying a resource while the GPU may still
//! reference it goes through the W2 deferred-delete queue instead of an immediate release.

#![allow(unsafe_code)] // the Send marker for the COM session and the self-test's mapped writes

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use redstone_diag::{Level, counter, diag, evidence};
use redstone_gpu::cmd::{CommandContext, CommandError, CommandSync, ComputeBinding, RetireQueue};
use redstone_gpu::contracts::{BufferDescription, ContractError, ScissorRect, StrideBytes};
use redstone_gpu::device::feature_level_text;
use redstone_gpu::swapchain::color_space_name;
use redstone_gpu::{
    Buffer, BufferUsage, CbvSrvUavHeap, ClearHint, ColorAttachment, ComputePipeline,
    ComputePipelineDesc, DEFAULT_WAIT_TIMEOUT, DepthAttachment, DescriptorError, Device,
    DeviceConfig, DrawBinding, DrawHeap, GpuError, GpuFormat, GpuPass, GpuPassTimers,
    GraphicsPipeline, MapAccess, PipelineCache, PipelineError, RING_SLOTS, ResourceError,
    RootSignatureCache, Sampler, SamplerDescription, SamplerHeap, Texture, TextureDescription,
    TextureUsage, TextureView, gpu_timing_requested,
};
use redstone_gpu::{
    ConfigureOutcome, HdrConfig, HdrMode, HdrOutput, PresentMode, PresentStatus, ResourceState,
    ResourceUse, Surface, SurfaceConfig, SurfaceError, SwapChainFormat,
};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Direct3D12::{D3D12_CPU_DESCRIPTOR_HANDLE, ID3D12Resource};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R10G10B10A2_UNORM,
};
use windows::Win32::Graphics::Dxgi::IDXGIFactory4;
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;

use redstone_ffx::FfxError;
use redstone_ffx::framegen::{
    CameraBasis, FramegenRuntime, PrepareInputs, PresentCallback, SwapChainRequest,
};
use redstone_ffx::motion::MotionStage;
use redstone_ffx::radiance_cache::{NrcConfig, NrcRuntime};
use redstone_ffx::upscale::{CameraParams, UpscaleInputs};
use redstone_rt::scene::SectionUpload;

use crate::blit::{self, BlitParamValues, BlitPipelines, BlitVariant};
use crate::graphics::{self, PipelineBuildError};
use crate::query_raw;
use crate::surface_dump;
use crate::surface_raw;

/// The Java `dx12SetUpscaleParams` state (mode: 0 = bilinear, 1 = CAS; sharpness 0..1).
///
/// The CAS value is consumed by [`crate::blit`] on the sampled world present (`upscale_mode == 1
/// && sharpness > 0`), exactly the oracle's predicate; an FSR4 output bypasses CAS. The same
/// normalized sharpness is mirrored into the FSR4 runtime, which carries it in
/// `ffxDispatchDescUpscale` (`enableSharpening`/`sharpness`) for the next FSR4 dispatch.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(crate) struct UpscaleParams {
    pub(crate) mode: i32,
    pub(crate) sharpness: f32,
}

/// The last `dx12Fsr4SetPresentInputs` push (present-path depth/MV handles).
///
/// The present path itself is deferred until the Rust frame-capture layer and the blit
/// upscale-source handoff land; recording the push lets the status/evidence lines distinguish
/// "Java never pushed inputs" from "inputs pushed but present dispatch not wired".
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(crate) struct Fsr4PresentInputs {
    pub(crate) depth: u64,
    pub(crate) motion_vectors: u64,
    pub(crate) render_width: u32,
    pub(crate) render_height: u32,
    pub(crate) pushes: u64,
}

/// FSR4 path counters shared by the blit and present fallbacks.
#[derive(Debug, Default)]
pub(crate) struct Fsr4PathState {
    /// Successful blit-path dispatches (the oracle's `gFsrBlitPathSuccesses`).
    pub(crate) blit_successes: u64,
    /// Successful present fallback dispatches.
    pub(crate) present_successes: u64,
    /// Capture frame id of the last dispatch, so one frame never dispatches twice.
    pub(crate) last_dispatch_frame: u64,
    /// Last distinct skip reason (log once per reason).
    pub(crate) last_skip: Option<String>,
    /// Last distinct capture-lookup fallback reason (slot/frame mismatch).
    pub(crate) capture_fallback_logged: Option<String>,
    /// The present fallback has completed at least one frame (the oracle's
    /// `fsr4PresentPathClaimed`).
    pub(crate) present_path_used: bool,
    /// One-shot evidence for the present-path skip/defer.
    pub(crate) present_deferred_logged: bool,
}

/// Three display-sized FSR4 outputs, one per W2 command-ring slot.
#[derive(Default)]
pub(crate) struct Fsr4OutputRing {
    textures: [Option<Texture>; 3],
    width: u32,
    height: u32,
    format: Option<GpuFormat>,
}

impl Fsr4OutputRing {
    fn ensure(
        &mut self,
        device: &Device,
        width: u32,
        height: u32,
        format: GpuFormat,
    ) -> Result<(), BridgeError> {
        if self.width == width
            && self.height == height
            && self.format == Some(format)
            && self.textures.iter().all(Option::is_some)
        {
            return Ok(());
        }
        device
            .wait_idle(Some(DEFAULT_WAIT_TIMEOUT))
            .map_err(|source| BridgeError::Device { source })?;
        let usage = TextureUsage::NONE.with(TextureUsage::TEXTURE_BINDING | TextureUsage::UAV);
        let description = TextureDescription::texture_2d(format, width, height)
            .and_then(|description| description.with_usage(usage))
            .map_err(|source| BridgeError::Resource {
                kind: "create FSR4 output",
                source,
            })?;
        for slot in 0..self.textures.len() {
            self.textures[slot] =
                Some(Texture::create(device, &description).map_err(|source| {
                    BridgeError::Resource {
                        kind: "create FSR4 output",
                        source,
                    }
                })?);
        }
        self.width = width;
        self.height = height;
        self.format = Some(format);
        evidence(format!(
            "[dx12-fsr] output ring ready: 3x {}x{} fmt={} (allocated after device idle)",
            width,
            height,
            format.ordinal()
        ));
        Ok(())
    }

    fn get(&self, slot: usize) -> Option<&Texture> {
        self.textures.get(slot)?.as_ref()
    }
}

fn fsr4_skip(path: &mut Fsr4PathState, reason: String) {
    if path.last_skip.as_deref() != Some(&reason) {
        evidence(format!("[dx12-fsr] blit-path skipped: {reason}"));
        path.last_skip = Some(reason);
    }
}

/// The oracle's CAS predicate (`dx12_surface.cpp:1559-1566`).
///
/// `upscale_mode == 1 && sharpness > 0` requests the sharpen PSO; an upscaler (FSR4) output is
/// display-resolution and bypasses it, which is why this predicate is only consulted on the
/// non-upscaler sampled present.
fn sharpen_requested(upscale: UpscaleParams) -> bool {
    upscale.mode == 1 && upscale.sharpness > 0.0
}

fn capture_note(last: &mut Option<String>, text: String) {
    if last.as_deref() != Some(&text) {
        evidence(format!("[dx12-capture] {text}"));
        *last = Some(text);
    }
}

/// Record the FSR4 blit path into the caller's open list.
///
/// Returns `true` only when the output was upscaled, copied/blitted into the back buffer, and the
/// HUD overlay was composited after it. Any failure returns `false` **without** committing the
/// latch, so `blit_surface` falls back to the bilinear path for that frame.
#[allow(clippy::too_many_arguments)]
fn fsr4_blit_path(
    session: &mut Session,
    fsr4: &mut redstone_ffx::upscale::Fsr4Runtime,
    path: &mut Fsr4PathState,
    encoder: &mut CommandEncoder,
    objects: &HandleTable<Object>,
    source: &Texture,
    surface_width: u32,
    surface_height: u32,
    surface_format: DXGI_FORMAT,
    back_buffer: &ID3D12Resource,
    rtv: D3D12_CPU_DESCRIPTOR_HANDLE,
    depth_hint: Option<&Texture>,
    hdr: bool,
    paper_white_nits: u32,
    compose_hud: bool,
    present_path: bool,
) -> bool {
    if !fsr4.is_active() {
        return false;
    }
    let frame_id = session.capture.frame_id();
    if frame_id == 0 || path.last_dispatch_frame == frame_id {
        return false;
    }
    let slot = encoder.context.current_slot();
    let mut capture_slot = slot;
    let mut view = session.capture.captured(slot, frame_id);
    if view.is_none() {
        if let Some(capture) = session.capture.captured_any(frame_id) {
            if let Some((stored_slot, _stored_frame)) = session.capture.capture_location() {
                capture_slot = stored_slot;
                capture_note(
                    &mut path.capture_fallback_logged,
                    format!(
                        "blit found the frame's capture in slot={stored_slot} \
                         (requested slot={slot})"
                    ),
                );
            }
            view = Some(capture);
        } else if session.capture.capture_location().is_some() {
            capture_note(
                &mut path.capture_fallback_logged,
                "blit lookup missed; a stored capture exists for a different frame".to_owned(),
            );
        }
    }
    if view.is_none() {
        let Some(depth_hint) = depth_hint else {
            fsr4_skip(
                path,
                "no captured depth/MV and no present depth hint".to_owned(),
            );
            return false;
        };
        let device = &session.device;
        // Same tracker-owned transition as the capture hook: the requested depth is the Java-pushed
        // main render target, which can still be the open world pass's `DEPTH_WRITE` attachment.
        if let Err(error) = encoder
            .context
            .transition_texture(depth_hint, ResourceUse::ShaderRead)
        {
            fsr4_skip(path, format!("depth-only capture transition: {error}"));
            return false;
        }
        let guard = redstone_gpu::cmd::ForeignDispatch::begin(&mut encoder.context);
        let Some(list) = guard.command_list() else {
            drop(guard);
            let _ = encoder
                .context
                .transition_texture(depth_hint, ResourceUse::Common);
            return false;
        };
        let captured = session.capture.capture_depth_only(
            device,
            list,
            capture_slot,
            depth_hint.raw(),
            (surface_width, surface_height),
            None,
        );
        drop(guard);
        if let Err(error) = encoder
            .context
            .transition_texture(depth_hint, ResourceUse::Common)
        {
            fsr4_skip(path, format!("depth-only capture COMMON restore: {error}"));
        }
        if let Err(error) = captured {
            fsr4_skip(path, format!("depth-only capture failed: {error}"));
            return false;
        }
        capture_note(
            &mut path.capture_fallback_logged,
            "blit used depth-only fallback (no matching depth+MV capture)".to_owned(),
        );
        view = session.capture.captured(capture_slot, frame_id);
    }
    let (frame, depth_raw, mv_raw) = {
        let Some(view) = view else {
            fsr4_skip(
                path,
                "capture vanished after depth-only fallback".to_owned(),
            );
            return false;
        };
        // The borrow ends with this block; the capture slot owns the textures for the whole frame
        // (it is recreated only after a device wait, before this call).
        (
            view.frame,
            view.depth.raw() as *const ID3D12Resource,
            view.mv.raw() as *const ID3D12Resource,
        )
    };
    let color_format = source.dxgi_format().0 as u32;
    let render = frame.render;
    let out = (surface_width, surface_height);

    // Prepare before recording any barrier: a recreate requires device idle + context shutdown.
    let mut prepared =
        fsr4.prepare_dispatch(session.device.raw_device(), render, out, color_format);
    if matches!(prepared, Err(FfxError::ContextRecreateRequired { .. })) {
        if let Err(error) = session.device.wait_idle(Some(DEFAULT_WAIT_TIMEOUT)) {
            fsr4_skip(
                path,
                format!("device idle before context recreate: {error}"),
            );
            return false;
        }
        fsr4.shutdown();
        prepared = fsr4.prepare_dispatch(session.device.raw_device(), render, out, color_format);
    }
    if let Err(error) = prepared {
        fsr4_skip(path, format!("context not ready: {error}"));
        return false;
    }
    if let Err(error) = session.fsr4_outputs.ensure(
        &session.device,
        surface_width,
        surface_height,
        source.description().format(),
    ) {
        fsr4_skip(path, format!("output ring: {error}"));
        return false;
    }
    let output_raw =
        session.fsr4_outputs.get(slot).expect("ring ensured").raw() as *const ID3D12Resource;
    // SAFETY: both pointers came from capture/output textures owned by this session for the whole
    // frame (recreation happens only after a device wait, before this call); the borrows are
    // scoped to the recording below and no owner is dropped.
    let (depth, motion_vectors, output) = unsafe { (&*depth_raw, &*mv_raw, &*output_raw) };

    // The game colour is the main render target: it can still be a `RENDER_TARGET` attachment of
    // the open world pass here. Transition it through **this encoder's** tracker, which already
    // knows that state (the frontend pass and the blit share `Dx12Device.sharedEncoder`); the old
    // hard-coded `COMMON` raw barrier was the other half of the per-frame 527 pair.
    if let Err(error) = encoder
        .context
        .transition_texture(source, ResourceUse::ShaderRead)
    {
        fsr4_skip(path, format!("FSR4 colour transition: {error}"));
        return false;
    }
    let timing_key = encoder.gpu_timing_key();
    let guard = redstone_gpu::cmd::ForeignDispatch::begin(&mut encoder.context);
    let Some(list) = guard.command_list() else {
        drop(guard);
        let _ = encoder
            .context
            .transition_texture(source, ResourceUse::Common);
        return false;
    };
    surface_raw::transition(
        list,
        output,
        ResourceState::COMMON,
        ResourceState::UNORDERED_ACCESS,
    );
    let inputs = UpscaleInputs {
        command_list: list,
        color: source.raw(),
        depth,
        motion_vectors,
        output,
        render_size: render,
        upscale_size: out,
        jitter: frame.camera.jitter,
        reset: frame.synthetic_mv,
        camera: CameraParams {
            near: frame.camera.near,
            far: frame.camera.far,
            fov_y: frame.camera.fov_y,
        },
        color_format,
    };
    // The FSR 4 dispatch records into the raw list this guard already holds, so the opt-in GPU
    // timing ring writes its span timestamps on that same list without entering a second guard.
    if let Some(timers) = session.gpu_timing.as_mut() {
        timers.begin_pass_on_list(list, timing_key, GpuPass::FsrUpscale);
    }
    let dispatched = fsr4.dispatch(session.device.raw_device(), &inputs);
    if let Some(timers) = session.gpu_timing.as_mut() {
        timers.end_pass_on_list(list, timing_key, GpuPass::FsrUpscale);
    }
    // Always restore the actual states before returning, success or failure.
    surface_raw::transition(
        list,
        output,
        ResourceState::UNORDERED_ACCESS,
        ResourceState::COMMON,
    );
    drop(guard);
    if let Err(error) = encoder
        .context
        .transition_texture(source, ResourceUse::Common)
    {
        fsr4_skip(path, format!("FSR4 colour COMMON restore: {error}"));
    }
    let stats = match dispatched {
        Ok(stats) => stats,
        Err(error) => {
            fsr4_skip(path, format!("dispatch failed: {error}"));
            return false;
        }
    };

    // The exact-size copy fast path is only valid when the output already carries the back
    // buffer's transfer. An HDR10 back buffer is PQ-encoded and the FSR4 output is SDR-encoded
    // (the world target is RGBA8), so HDR always takes the sampled blit — the oracle always
    // draws, it has no copy path at all (`dx12_surface.cpp:1497-1617`).
    let output_matches = !hdr
        && session.fsr4_outputs.get(slot).is_some_and(|output| {
            output.width() == surface_width
                && output.height() == surface_height
                && output.dxgi_format().0 == surface_format.0
        });
    if output_matches {
        {
            let guard = redstone_gpu::cmd::ForeignDispatch::begin(&mut encoder.context);
            let Some(list) = guard.command_list() else {
                return false;
            };
            surface_raw::transition(
                list,
                output,
                ResourceState::COMMON,
                ResourceState::COPY_SOURCE,
            );
        }
        let output = session.fsr4_outputs.get(slot).expect("ring ensured");
        encoder.gpu_pass_begin(
            &mut session.gpu_timing,
            &session.device,
            GpuPass::PresentBlit,
        );
        let copied = surface_raw::copy_to_back_buffer(
            &mut encoder.context,
            back_buffer,
            output,
            surface_width,
            surface_height,
        );
        encoder.gpu_pass_end(&mut session.gpu_timing, GpuPass::PresentBlit);
        if let Err(error) = copied {
            fsr4_skip(path, format!("output copy failed: {error}"));
            return false;
        }
        {
            let guard = redstone_gpu::cmd::ForeignDispatch::begin(&mut encoder.context);
            let Some(list) = guard.command_list() else {
                return false;
            };
            surface_raw::transition(
                list,
                output.raw(),
                ResourceState::COPY_SOURCE,
                ResourceState::COMMON,
            );
        }
    } else {
        // FSR4 output is display-resolution: CAS must not run over it (the oracle skips
        // sharpening for every SR output, `dx12_surface.cpp:1563`). Under HDR the present takes
        // the PQ variant; no upscaler output is ever sharpened.
        let variant = BlitVariant::present(hdr, false);
        let values = BlitParamValues::for_variant(variant, paper_white_nits, 0.0, 0, 0);
        let pipeline = match session.blit.pipeline_for(
            &session.device,
            &mut session.pipeline_cache,
            &mut session.roots,
            surface_format,
            variant,
        ) {
            Ok(pipeline) => pipeline,
            Err(error) => {
                fsr4_skip(path, format!("FSR4 blit pipeline: {error}"));
                return false;
            }
        };
        let output = session.fsr4_outputs.get(slot).expect("ring ensured");
        let back_buffer_view = blit::ScaledBackBuffer {
            back_buffer,
            rtv,
            width: surface_width,
            height: surface_height,
        };
        encoder.gpu_pass_begin(
            &mut session.gpu_timing,
            &session.device,
            GpuPass::PresentBlit,
        );
        let blitted = blit::record_scaled_blit(
            &mut encoder.context,
            &session.device,
            &mut session.blit,
            &pipeline,
            output,
            &back_buffer_view,
            variant,
            values,
        );
        encoder.gpu_pass_end(&mut session.gpu_timing, GpuPass::PresentBlit);
        if let Err(error) = blitted {
            fsr4_skip(path, format!("FSR4 scaled blit: {error}"));
            return false;
        }
    }

    if compose_hud {
        let back_buffer_view = blit::ScaledBackBuffer {
            back_buffer,
            rtv,
            width: surface_width,
            height: surface_height,
        };
        // HUD-after-upscale: the FSR output is in the back buffer, composite the native GUI on
        // top. (`hud_native=1` only; no-op without a pushed overlay.)
        session.compose_hud_overlay(
            objects,
            &mut encoder.context,
            timing_key,
            &back_buffer_view,
            surface_format,
            "fsr4",
            hdr,
            paper_white_nits,
        );
    }

    let (counter, label) = if present_path {
        (&mut path.present_successes, "present")
    } else {
        (&mut path.blit_successes, "blit")
    };
    *counter = counter.saturating_add(1);
    path.last_dispatch_frame = frame_id;
    path.last_skip = None;
    if *counter <= 3 || *counter % 600 == 0 {
        evidence(format!(
            "[dx12-fsr] {label}-path dispatch ok #{}: src={}x{} out={}x{} inputs=depth=REAL \
             mv={} slot={slot} capture_slot={capture_slot} reset={} sharpen={} sharpness={:.2} \
             ({:.2} ms)",
            *counter,
            render.0,
            render.1,
            out.0,
            out.1,
            if frame.synthetic_mv {
                "SYNTHETIC"
            } else {
                "REAL"
            },
            u8::from(stats.reset),
            u8::from(stats.enable_sharpening),
            stats.sharpness,
            stats.millis
        ));
    }
    true
}

/// Try to attach AMD Frame Generation to a freshly configured surface.
///
/// This is the live half of `docs/FFX.md` §9.2: FFX **creates** the ForHwnd FI swapchain and the
/// FG context, then the surface adopts that swapchain for acquire/present. The caller has just
/// configured the surface-owned swapchain, so any failure below leaves exactly that normal
/// present path in place (R3 fallback); the returned message is logged once.
///
fn framegen_attach(
    session: &Session,
    surface: &mut Surface,
    framegen: &mut FramegenRuntime,
) -> Result<(), String> {
    let device = &session.device;
    let width = surface.width();
    let height = surface.height();
    let format = surface.format().dxgi().0 as u32;
    let hwnd = surface.hwnd().0 as usize;
    // The FI swapchain + FG context compile driver shaders and allocate display-sized resources;
    // never create them while a frame is in flight (the oracle creates both in configureSurface,
    // before frame 1, `amd_fg.cpp:1734-1934`).
    device
        .wait_idle(Some(DEFAULT_WAIT_TIMEOUT))
        .map_err(|error| format!("[dx12-fg] live attach: device idle failed: {error}"))?;
    // SAFETY: the adapter is live; GetParent returns an owned IDXGIFactory4.
    let factory: IDXGIFactory4 = unsafe { device.raw_adapter().GetParent() }
        .map_err(|error| format!("[dx12-fg] live attach: adapter factory: {error}"))?;
    // One flip-model swapchain per HWND: FFX's ForHwnd create returns a runtime error while the
    // surface-owned swapchain is alive (measured on this driver). Release it first; a failed
    // attach rebuilds it below, so the fallback is still the normal present path.
    surface
        .release_swapchain_for_external(device, Some(DEFAULT_WAIT_TIMEOUT))
        .map_err(|error| {
            format!("[dx12-fg] live attach: releasing the surface swapchain failed: {error}")
        })?;
    let request = SwapChainRequest {
        hwnd,
        width,
        height,
        format,
        buffer_count: redstone_gpu::swapchain::SURFACE_BUFFER_COUNT,
        // The PQ peak the FG dispatch converts PQ codes with (`minMaxLuminance[1]`). The oracle
        // uses `max(displayPeak, paperWhite)`; `redstone_gpu::Surface` does not expose the probed
        // panel peak, so the paper white (the content's white) and the oracle's 1000-nit fallback
        // are the honest bounds this layer can supply.
        hdr_max_nits: (surface.hdr_config().paper_white_nits.clamp(80, 2000) as f32).max(1000.0),
        ..SwapChainRequest::default()
    };
    if let Err(error) =
        framegen.create_swapchain(device.raw_device(), &factory, device.queue().raw(), request)
    {
        restore_after_failed_attach(surface, device);
        return Err(format!(
            "[dx12-fg] live attach: FI swapchain create failed: {error}; fallback=surface-owned \
             swapchain"
        ));
    }
    if let Err(error) = framegen.ensure_context(
        device.raw_device(),
        (width, height),
        (width, height),
        format,
    ) {
        framegen.shutdown();
        restore_after_failed_attach(surface, device);
        return Err(format!(
            "[dx12-fg] live attach: FG context create failed: {error}; fallback=surface-owned \
             swapchain"
        ));
    }
    let Some(swapchain3) = framegen
        .swapchain_handle()
        .and_then(|swapchain| swapchain.as_swapchain3())
    else {
        framegen.shutdown();
        restore_after_failed_attach(surface, device);
        return Err(
            "[dx12-fg] live attach: FFX swapchain does not expose IDXGISwapChain3; fallback=\
             surface-owned swapchain"
                .to_owned(),
        );
    };
    if let Err(error) = surface.adopt_external_swapchain(device, swapchain3) {
        framegen.shutdown();
        restore_after_failed_attach(surface, device);
        return Err(format!(
            "[dx12-fg] live attach: surface adoption failed: {error}; fallback=surface-owned \
             swapchain"
        ));
    }
    evidence(format!(
        "[dx12-fg] LIVE FG surface attached: {}x{} fmt={} buffers={} hwnd=0x{hwnd:x} \
         (ForHwnd FI swapchain adopted; PrepareV2 runs at the blit tail)",
        surface.width(),
        surface.height(),
        surface.format().dxgi().0,
        surface.buffer_count()
    ));
    Ok(())
}

/// Rebuild the surface-owned swapchain after a failed FI attach (the attach released it first).
fn restore_after_failed_attach(surface: &mut Surface, device: &Device) {
    if let Err(error) = surface.restore_created_swapchain(device, Some(DEFAULT_WAIT_TIMEOUT)) {
        evidence(format!(
            "[dx12-fg] live attach fallback: restoring the surface swapchain failed: {error}"
        ));
    }
}

/// Run AMD Frame Generation's per-frame `Configure` + `PrepareV2` at the blit tail.
///
/// Called once per rendered frame, after the world path (and HUD fallback) wrote the back buffer
/// and before Java submits/presents. The FG `frameID` advances by exactly one per rendered frame;
/// a duplicate call in the same capture frame is skipped so a second blit cannot break the rule.
///
/// The provider leaves its root signature/descriptor heap/PSO bound on our command list, so the
/// dispatch runs inside [`redstone_gpu::cmd::ForeignDispatch`] and the guard's `Drop` invalidates
/// the cached draw state (the oracle's `rebindOwnDrawState`, `amd_fg.cpp:2343`).
fn framegen_prepare_frame(
    session: &mut Session,
    framegen: &mut FramegenRuntime,
    encoder: &mut CommandEncoder,
    present_callback: Option<PresentCallback>,
) -> bool {
    if !framegen.is_active() {
        return false;
    }
    let frame_id = session.capture.frame_id();
    if frame_id == 0 || session.fg_prepared_frame == Some(frame_id) {
        return false;
    }
    // Snapshot the capture (raw pointers + Copy camera data): the capture textures are stable for
    // the whole frame (they are recreated only after a device wait, before this call).
    let captured = session.capture.captured_any(frame_id).map(|view| {
        (
            view.depth.raw() as *const ID3D12Resource,
            view.mv.raw() as *const ID3D12Resource,
            view.frame.render,
            view.frame.camera,
            view.frame.synthetic_mv,
        )
    });
    let (depth_raw, motion_raw, render, camera, synthetic) = captured.unwrap_or((
        std::ptr::null(),
        std::ptr::null(),
        (0, 0),
        redstone_ffx::capture::CameraCapture::depth_only(16.0 / 9.0),
        true,
    ));
    let motion_estimate = Some(session.capture.motion_estimate());
    // SAFETY: the pointers came from capture textures owned by this session for the whole frame;
    // no owner is dropped while the borrows below are live.
    let (depth, motion_vectors) = unsafe {
        (
            (!depth_raw.is_null()).then(|| &*depth_raw),
            (!motion_raw.is_null()).then(|| &*motion_raw),
        )
    };
    let timing_key = encoder.gpu_timing_key();
    let guard = redstone_gpu::cmd::ForeignDispatch::begin(&mut encoder.context);
    let Some(list) = guard.command_list() else {
        return false;
    };
    let inputs = PrepareInputs {
        command_list: list,
        depth,
        motion_vectors,
        render_size: render,
        jitter: camera.jitter,
        camera: CameraParams {
            near: camera.near,
            far: camera.far,
            fov_y: camera.fov_y,
        },
        camera_basis: CameraBasis {
            position: camera.camera_pos,
            up: camera.camera_up,
            right: camera.camera_right,
            forward: camera.camera_fwd,
        },
        frame_time_ms: None,
        reset: synthetic,
        motion_estimate,
        synthetic_capture: synthetic,
        present_callback,
    };
    // Frame Generation's generated/presented frames run on FFX's own queue/thread and are never
    // measured here. This span covers only the `Prepare` work FFX records on this app-queue list.
    if let Some(timers) = session.gpu_timing.as_mut() {
        timers.begin_pass_on_list(list, timing_key, GpuPass::FgPrepare);
    }
    let outcome = framegen.prepare(&inputs);
    if let Some(timers) = session.gpu_timing.as_mut() {
        timers.end_pass_on_list(list, timing_key, GpuPass::FgPrepare);
    }
    drop(guard);
    session.fg_prepared_frame = Some(frame_id);
    match outcome {
        Ok(_stats) => true,
        Err(error) => {
            let line = format!("[dx12-fg] live prepare skipped: {error}");
            if session.fg_prepare_log.as_deref() != Some(&line) {
                evidence(&line);
                session.fg_prepare_log = Some(line);
            }
            false
        }
    }
}

/// The stride a `dx12CreateBuffer` buffer is declared with.
///
/// The frozen ABI's `createBuffer(usage, size)` carries no stride, and the C++ oracle kept the
/// declared size as one byte-array record. `contracts::BufferDescription` requires an explicit
/// stride (`renderer/docs/CONTRACTS.md` §1), so the boundary says "one byte record" explicitly.
/// FFX-facing buffers (W5) must use a stride-carrying path rather than this export; the JNI
/// contract has nowhere to put a record size.
pub(crate) const BRIDGE_BUFFER_STRIDE: u32 = 1;

/// Next process-unique key for a command encoder's opt-in GPU timing capture (`CommandEncoder::timing_key`).
///
/// Never reused, so an aborted or completed capture can never be re-bound to an encoder created
/// after the original one was destroyed.
static NEXT_ENCODER_TIMING_KEY: AtomicU64 = AtomicU64::new(1);

/// One-shot evidence line for the opt-in LabPBR raw `_s` sample probe (`DX12_PT_LABPBR_DEBUG`).
static LABPBR_DEBUG_PROBE_LOGGED: AtomicBool = AtomicBool::new(false);

/// One-shot evidence line for the path-trace four-signal RR bypass (guided-modulation opt-in
/// default and the explicit `DX12_PT_RR_BYPASS` diagnostic; see
/// `redstone_ffx::rayregen::path_trace_rr_bypass_decision`).
static PATH_TRACE_RR_BYPASS_LOGGED: AtomicBool = AtomicBool::new(false);

/// One-shot evidence line for the selected path-trace signal work mode
/// (`DX12_PT_SIGNAL_MODE=auto|nrc|full`; NRC-only and full both describe the same b2 flag the
/// shader reads).
static PATH_TRACE_SIGNAL_MODE_LOGGED: AtomicBool = AtomicBool::new(false);

/// Opt-out for per-encoder draw descriptor ownership (`DX12_DRAW_HEAP_SHARED=1`).
///
/// The default is per-encoder ownership: `create_command_encoder` leaves the new context's
/// draw-heap slot empty, and its first descriptor push lazily creates a [`DrawHeap`] owned by
/// that encoder alone. Only the literal value `"1"` restores the shared session ring; the
/// variable is read once for the process lifetime.
static DRAW_HEAP_SHARED: OnceLock<bool> = OnceLock::new();

/// Strict `=1` parsing for `DX12_DRAW_HEAP_SHARED`. Anything else, including unset, keeps the
/// default per-encoder draw heap ownership.
fn draw_heap_shared_from_value(value: Option<&str>) -> bool {
    value == Some("1")
}

/// Whether to restore the legacy shared session draw heap instead of the default per-encoder
/// ownership (`DX12_DRAW_HEAP_SHARED=1`, read once).
fn draw_heap_shared_opt_out() -> bool {
    *DRAW_HEAP_SHARED.get_or_init(|| {
        let value = std::env::var("DX12_DRAW_HEAP_SHARED").ok();
        draw_heap_shared_from_value(value.as_deref())
    })
}

/// One-shot evidence line describing which draw descriptor heap ownership mode is active.
static DRAW_HEAP_OWNERSHIP_LOGGED: AtomicBool = AtomicBool::new(false);

/// Capability line returned before a device exists (the oracle printed the same zeros from an
/// empty `gCtx`, `native/src/dx12_device.cpp:1448-1460`).
pub(crate) const ZERO_CAPABILITIES: &str =
    "featureLevel=0_0;raytracing=0.0;device5=0;meshShader=none;vrs=0;samplerFeedback=none";

/// Process-wide bridge state. `OnceLock` makes creation race-free; the `Mutex` serializes access
/// because Java calls the render exports from the render thread and the async worker pool.
static BRIDGE: OnceLock<Mutex<Bridge>> = OnceLock::new();

/// A typed JNI-bridge failure.
#[derive(Debug, thiserror::Error)]
pub(crate) enum BridgeError {
    /// No device exists and the operation needs one but may not create it.
    #[error("the D3D12 session is not initialised (dx12CreateDevice has not run)")]
    NotInitialized,
    /// The handle does not address a slot in this process.
    #[error("resource handle 0x{handle:016X} is not registered (never created, or destroyed)")]
    UnknownHandle { handle: u64 },
    /// The slot exists but belongs to a later generation: the handle outlived its object.
    #[error(
        "resource handle 0x{handle:016X} is stale: the object was destroyed and the slot reused"
    )]
    StaleHandle { handle: u64 },
    /// The handle is alive but holds a different object kind.
    #[error("resource handle 0x{handle:016X} is a {actual}, not a {expected}")]
    WrongKind {
        handle: u64,
        expected: &'static str,
        actual: &'static str,
    },
    /// A Java argument cannot be represented.
    #[error("invalid argument: {message}")]
    Argument { message: String },
    /// Device creation or a device-level query failed.
    #[error("dx12 device: {source}")]
    Device {
        #[source]
        source: GpuError,
    },
    /// Resource creation/access failed.
    #[error("{kind}: {source}")]
    Resource {
        kind: &'static str,
        #[source]
        source: ResourceError,
    },
    /// Descriptor-heap creation/view creation failed.
    #[error("{kind}: {source}")]
    Descriptor {
        kind: &'static str,
        #[source]
        source: DescriptorError,
    },
    /// A command-list recording/submit operation failed.
    #[error("{kind}: {source}")]
    Command {
        kind: &'static str,
        #[source]
        source: CommandError,
    },
    /// A contract type rejected the request.
    #[error("{kind}: {source}")]
    Contract {
        kind: &'static str,
        #[source]
        source: ContractError,
    },
    /// A surface lifecycle operation failed.
    #[error("{kind}: {source}")]
    Surface {
        kind: &'static str,
        #[source]
        source: SurfaceError,
    },
    /// The packed graphics-pipeline descriptor is malformed (a Java packing bug, not a GPU one).
    #[error("dx12CreateGraphicsPipeline: {source}")]
    PipelineDesc {
        #[source]
        source: PipelineBuildError,
    },
    /// A W2 pipeline-layer operation failed.
    #[error("{kind}: {source}")]
    Pipeline {
        kind: &'static str,
        #[source]
        source: PipelineError,
    },
    /// The device was lost; `report` is the `[dx12-device] DEVICE LOST …` line.
    #[error("device lost: {report}")]
    DeviceLost { report: String },
    /// The presented-frame PPM dump failed (unsupported format, truncated readback, or I/O).
    #[error("{message}")]
    PresentDump { message: String },
}

impl BridgeError {
    /// Whether this failure is a destroyed/never-created handle (destructors treat it as benign).
    pub(crate) fn is_handle_noise(&self) -> bool {
        matches!(
            self,
            Self::UnknownHandle { .. } | Self::StaleHandle { .. } | Self::WrongKind { .. }
        )
    }
}

// ---------------------------------------------------------------------------
// Handle table: (generation << 32) | (slot + 1)
// ---------------------------------------------------------------------------

const HANDLE_INDEX_BITS: u32 = 32;
const HANDLE_INDEX_MASK: u64 = u32::MAX as u64;
const FIRST_GENERATION: u32 = 1;

/// Pack a live slot index and its generation into the opaque `jlong` handle.
pub(crate) fn pack_handle(index: u32, generation: u32) -> u64 {
    debug_assert!(generation >= FIRST_GENERATION);
    (u64::from(generation) << HANDLE_INDEX_BITS) | (u64::from(index) + 1)
}

/// Decode a handle into the slot index and generation. `None` for `0` and malformed values.
pub(crate) fn unpack_handle(raw: u64) -> Option<(u32, u32)> {
    let generation = (raw >> HANDLE_INDEX_BITS) as u32;
    let index = (raw & HANDLE_INDEX_MASK) as u32;
    if generation < FIRST_GENERATION || index == 0 {
        return None;
    }
    Some((index - 1, generation))
}

fn next_generation(generation: u32) -> u32 {
    match generation.wrapping_add(1) {
        0 => FIRST_GENERATION,
        next => next,
    }
}

struct Slot<T> {
    generation: u32,
    value: Option<T>,
}

/// The slot registry behind the `jlong` handles.
///
/// It is deliberately not a map from pointer to object: a freed address can be reused by the
/// allocator (the oracle's `RtvDsvKey` incident, `renderer/docs/RESOURCES.md` §7), so a stale
/// handle must fail instead of silently addressing another resource.
pub(crate) struct HandleTable<T> {
    slots: Vec<Slot<T>>,
    free: Vec<u32>,
}

impl<T> Default for HandleTable<T> {
    fn default() -> Self {
        Self {
            slots: Vec::new(),
            free: Vec::new(),
        }
    }
}

impl<T> HandleTable<T> {
    /// Register `value` and return its handle. A freed slot is reused with a bumped generation.
    pub(crate) fn insert(&mut self, value: T) -> u64 {
        if let Some(index) = self.free.pop() {
            let slot = &mut self.slots[index as usize];
            slot.value = Some(value);
            pack_handle(index, slot.generation)
        } else {
            let index = self.slots.len() as u32;
            self.slots.push(Slot {
                generation: FIRST_GENERATION,
                value: Some(value),
            });
            pack_handle(index, FIRST_GENERATION)
        }
    }

    fn locate(&self, raw: u64) -> Result<(u32, u32), BridgeError> {
        let Some((index, generation)) = unpack_handle(raw) else {
            return Err(BridgeError::UnknownHandle { handle: raw });
        };
        let Some(slot) = self.slots.get(index as usize) else {
            return Err(BridgeError::UnknownHandle { handle: raw });
        };
        if slot.generation != generation || slot.value.is_none() {
            return Err(BridgeError::StaleHandle { handle: raw });
        }
        Ok((index, generation))
    }

    /// Resolve a live handle.
    pub(crate) fn get(&self, raw: u64) -> Result<&T, BridgeError> {
        let (index, _) = self.locate(raw)?;
        self.slots[index as usize]
            .value
            .as_ref()
            .ok_or(BridgeError::StaleHandle { handle: raw })
    }

    /// Resolve a live handle mutably.
    pub(crate) fn get_mut(&mut self, raw: u64) -> Result<&mut T, BridgeError> {
        let (index, _) = self.locate(raw)?;
        self.slots[index as usize]
            .value
            .as_mut()
            .ok_or(BridgeError::StaleHandle { handle: raw })
    }

    /// Remove and return the object. The handle becomes stale immediately.
    pub(crate) fn take(&mut self, raw: u64) -> Result<T, BridgeError> {
        let (index, _) = self.locate(raw)?;
        let slot = &mut self.slots[index as usize];
        let value = slot
            .value
            .take()
            .ok_or(BridgeError::StaleHandle { handle: raw })?;
        slot.generation = next_generation(slot.generation);
        self.free.push(index);
        Ok(value)
    }

    /// Resolve two live handles, one mutably and one immutably.
    ///
    /// The command layer needs e.g. a `&mut Buffer` (the copy source is CPU-repacked through
    /// its mapping) next to a `&Texture` for one recording call; going through the slot vector
    /// once is what keeps that a safe borrow instead of aliasing.
    pub(crate) fn get_mut_and_ref(
        &mut self,
        mutable: u64,
        shared: u64,
    ) -> Result<(&mut T, &T), BridgeError> {
        let (mutable_index, _) = self.locate(mutable)?;
        let (shared_index, _) = self.locate(shared)?;
        if mutable_index == shared_index {
            return Err(BridgeError::Argument {
                message: format!(
                    "handles 0x{mutable:016X} and 0x{shared:016X} are the same object; this \
                     call needs two distinct objects"
                ),
            });
        }
        let (low, high) = if mutable_index < shared_index {
            (mutable_index, shared_index)
        } else {
            (shared_index, mutable_index)
        };
        let (left, right) = self.slots.split_at_mut(high as usize);
        let (mutable_slot, shared_slot) = if mutable_index < shared_index {
            (&mut left[low as usize], &right[0])
        } else {
            (&mut right[0], &left[low as usize])
        };
        let mutable_value = mutable_slot
            .value
            .as_mut()
            .ok_or(BridgeError::StaleHandle { handle: mutable })?;
        let shared_value = shared_slot
            .value
            .as_ref()
            .ok_or(BridgeError::StaleHandle { handle: shared })?;
        Ok((mutable_value, shared_value))
    }

    /// Live object count (test evidence for the free-list reuse).
    #[cfg(test)]
    pub(crate) fn live(&self) -> usize {
        self.slots
            .iter()
            .filter(|slot| slot.value.is_some())
            .count()
    }

    /// Iterate the live values (used by the mask-stats open-list guard).
    pub(crate) fn values(&self) -> impl Iterator<Item = &T> {
        self.slots.iter().filter_map(|slot| slot.value.as_ref())
    }

    /// Iterate the live values mutably (used by the `dx12SetHdrConfig` push).
    pub(crate) fn values_mut(&mut self) -> impl Iterator<Item = &mut T> {
        self.slots.iter_mut().filter_map(|slot| slot.value.as_mut())
    }
}

// ---------------------------------------------------------------------------
// Registered objects
// ---------------------------------------------------------------------------

/// One registry entry. The kind is part of the contract: `dx12MapBuffer` on a texture is a bug,
/// not a reinterpretation.
pub(crate) enum Object {
    Texture(Texture),
    Buffer(Buffer),
    Sampler(Sampler),
    /// A persistent SRV plus the texture handle it was created from.
    ///
    /// W2's [`TextureView`] carries only a `ResourceId`, but the draw path needs both halves:
    /// `CommandContext::push_descriptors` transitions the sampled *texture* into
    /// `SHADER_RESOURCE` and copies the view's descriptor. Recording the creating handle keeps
    /// that an O(1) registry lookup instead of a scan per pushed descriptor.
    TextureView {
        /// The persistent shader-visible SRV.
        view: TextureView,
        /// Handle of the texture the view was created from.
        texture: u64,
    },
}

impl Object {
    pub(crate) const fn kind(&self) -> &'static str {
        match self {
            Self::Texture(_) => "texture",
            Self::Buffer(_) => "buffer",
            Self::Sampler(_) => "sampler",
            Self::TextureView { .. } => "texture view",
        }
    }
}

/// One registered command encoder: the W2 [`CommandContext`] behind a `jlong` handle.
pub(crate) struct CommandEncoder {
    pub(crate) context: CommandContext,
    /// Timestamp writes recorded into the current list, waiting for this encoder's submit.
    ///
    /// A query slot only becomes resolvable after its `EndQuery` reached `ExecuteCommandLists`;
    /// the bridge marks these slots on the pool after a real submit and drops the list entries
    /// when the encoder is destroyed without submitting (§1.4).
    query_writes: Vec<(u64, u32)>,
    /// Process-unique, never-reused key that binds an opt-in GPU timing capture to this encoder.
    ///
    /// The registry stores encoders inline in a `Vec`, so the entry's address can move when the
    /// table grows; a dedicated counter is the only stable identity across begin and submit.
    timing_key: u64,
}

impl CommandEncoder {
    pub(crate) const fn is_open(&self) -> bool {
        self.context.is_open()
    }

    /// Stable identity used by the opt-in GPU timing ring to bind a capture to this encoder.
    pub(crate) fn gpu_timing_key(&self) -> u64 {
        self.timing_key
    }

    /// Record the opening GPU timestamp of `pass` on this encoder's open list.
    ///
    /// This is a single `Option` branch when `DX12_GPU_TIMING` is not `1`: the off path owns no
    /// query heap, no readback buffer and performs no list access.
    pub(crate) fn gpu_pass_begin(
        &mut self,
        timers: &mut Option<GpuPassTimers>,
        device: &Device,
        pass: GpuPass,
    ) {
        let Some(timers) = timers.as_mut() else {
            return;
        };
        let key = self.gpu_timing_key();
        timers.begin_pass(device, &mut self.context, key, pass);
    }

    /// Record the closing GPU timestamp of `pass` on this encoder's open list.
    pub(crate) fn gpu_pass_end(&mut self, timers: &mut Option<GpuPassTimers>, pass: GpuPass) {
        let Some(timers) = timers.as_mut() else {
            return;
        };
        let key = self.gpu_timing_key();
        timers.end_pass(&mut self.context, key, pass);
    }
}

/// Record a pass-open timestamp when timing is enabled; the off path is one `Option` test.
///
/// Used where the caller already split the session borrow (for example a HUD or build helper that
/// owns the session fields rather than a `CommandEncoder`) and therefore cannot call the encoder
/// method. The caller's list must already be open.
fn gpu_pass_begin(
    timers: &mut Option<GpuPassTimers>,
    device: &Device,
    context: &mut CommandContext,
    key: u64,
    pass: GpuPass,
) {
    let Some(timers) = timers.as_mut() else {
        return;
    };
    timers.begin_pass(device, context, key, pass);
}

/// Record a pass-close timestamp when timing is enabled; the off path is one `Option` test.
fn gpu_pass_end(
    timers: &mut Option<GpuPassTimers>,
    context: &mut CommandContext,
    key: u64,
    pass: GpuPass,
) {
    let Some(timers) = timers.as_mut() else {
        return;
    };
    timers.end_pass(context, key, pass);
}

/// One registered graphics pipeline: the W2 object behind a `jlong` handle.
///
/// The handle owns an `Arc<GraphicsPipeline>`; the session's `PipelineCache` holds another
/// reference, which is what makes `dx12CreateGraphicsPipeline` idempotent by `CreateInfo`
/// identity. Destroying the last handle evicts the cache entry so the PSO is released.
pub(crate) struct PipelineEntry {
    pub(crate) pipeline: Arc<GraphicsPipeline>,
}

/// One registered compute pipeline: the W2 P69 object behind a `jlong` handle.
///
/// `dx12CreateComputePipeline` has no identity cache (the Java LOD/shader-pack layers cache the
/// handle themselves), so the registry owns the only strong reference. Destruction defers the
/// release while a list is open or the GPU may still reference the PSO/descriptor heap, exactly
/// like the graphics path.
pub(crate) struct ComputePipelineEntry {
    pub(crate) pipeline: ComputePipeline,
}

/// One registered timestamp query pool.
///
/// W2 has no query-heap type (`renderer/docs/JNI-BRIDGE.md` §7.2 gap 11), so the bridge owns the
/// D3D12 objects directly in [`query_raw`]. A pool is either a **real** timestamp heap plus its
/// READBACK buffer, or a **CPU tombstone** created when no device exists or heap/readback creation
/// failed. The tombstone is the crash unblock: `dx12CreateQueryPool` always returns a non-zero
/// handle for a positive size, `dx12WriteTimestamp` records only a CPU counter, and every read
/// returns `0` (`[dx12-native] query pool (W3 tombstone: timestamps return 0)`).
pub(crate) struct QueryPool {
    kind: QueryPoolKind,
    /// Timestamp slots (`dx12CreateQueryPool(size)`).
    size: u32,
    /// Writes accepted by `dx12WriteTimestamp` (evidence for the tombstone path; real writes also
    /// count so a destroy line can show the pool was used).
    writes: u64,
}

/// The two timestamp backends a registered pool can have.
enum QueryPoolKind {
    /// A real `D3D12_QUERY_HEAP_TYPE_TIMESTAMP` heap with its READBACK buffer.
    ///
    /// Boxed: the heap owns two GPU buffers, and the tombstone variant is empty — without the
    /// indirection every `QueryPool` entry would be sizeof(heap) bytes (`large_enum_variant`).
    Real(Box<query_raw::QueryHeap>),
    /// No GPU recording: writes are counted, reads return `0`.
    Tombstone,
}

impl QueryPool {
    /// Number of timestamp slots.
    pub(crate) const fn size(&self) -> u32 {
        self.size
    }

    /// Whether this pool is the CPU tombstone (no GPU timestamps).
    pub(crate) const fn is_tombstone(&self) -> bool {
        matches!(self.kind, QueryPoolKind::Tombstone)
    }

    /// The real heap, or `None` for the tombstone.
    fn real_mut(&mut self) -> Option<&mut query_raw::QueryHeap> {
        match &mut self.kind {
            QueryPoolKind::Real(heap) => Some(heap.as_mut()),
            QueryPoolKind::Tombstone => None,
        }
    }

    /// Count one accepted `dx12WriteTimestamp` call.
    fn record_write(&mut self) {
        self.writes = self.writes.saturating_add(1);
    }

    /// One-line backend description for debug/evidence lines.
    fn description(&self) -> String {
        match &self.kind {
            QueryPoolKind::Real(heap) => heap.summary(),
            QueryPoolKind::Tombstone => "W3 tombstone (reads return 0)".to_owned(),
        }
    }
}

// ---------------------------------------------------------------------------
// HUD overlay: the native-resolution GUI target Java pushes before every blit
// ---------------------------------------------------------------------------

/// The `hud_native` GUI overlay pushed by `dx12SetHudOverlay` (the oracle's `gHudTex`).
///
/// With `hud_native=1` the Java GUI is not drawn into the render-resolution world target: the
/// mixin swaps `GuiRenderer`'s target for a window-native `TextureTarget`, and
/// `Dx12HudTarget.pushOverlay()` hands that colour texture to the native layer immediately
/// before `dx12BlitSurface` (`java-mod/.../Dx12HudTarget.java:139-173`). The bridge composites it
/// over the presented world with a premultiplied-alpha blend (`crate::blit`
/// [`record_hud_composite`](crate::blit::record_hud_composite)), so text and icons stay at
/// display resolution while the world is upscaled.
///
/// The oracle kept a raw `Dx12Object*` (`dx12_surface.cpp:1024-1029,1254-1281`), so a resize that
/// destroyed the GUI target left a dangling pointer for one frame. This state stores the
/// generation-checked registry handle instead: an invalid push disables the overlay, and a
/// destroyed overlay texture clears it, so the frame always presents the world image.
#[derive(Default)]
pub(crate) struct HudOverlayState {
    /// Registry handle of the GUI colour texture; `None` = the overlay is off.
    handle: Option<u64>,
    /// The native GUI size Java pushed with the handle.
    ///
    /// Evidence only: the composite samples the whole texture, exactly like the oracle's
    /// `gHudW`/`gHudH` ("仅用于日志/健全性校验，实际采样整幅纹理", `dx12_surface.cpp:1250-1252`).
    width: u32,
    height: u32,
    /// Composites recorded (the oracle's `gHudCompositeOk`).
    composites: u64,
    /// Composites skipped after a push (the oracle's `gHudCompositeFail`).
    skips: u64,
    /// The last distinct skip reason: one log line per distinct reason (`gHudLastError`).
    last_skip: Option<String>,
    /// The last distinct invalid-push reason: one evidence line per distinct reason.
    last_reject: Option<String>,
}

impl HudOverlayState {
    /// The pushed GUI texture handle, or `None` when the overlay is off.
    pub(crate) const fn handle(&self) -> Option<u64> {
        self.handle
    }

    /// The pushed native GUI size (evidence only).
    pub(crate) const fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Store a push; returns whether anything changed (the oracle logs only on change).
    fn set(&mut self, handle: u64, width: u32, height: u32) -> bool {
        let changed = self.handle != Some(handle) || self.width != width || self.height != height;
        self.handle = Some(handle);
        self.width = width;
        self.height = height;
        changed
    }

    /// Disable the overlay; `true` when it was on (so the caller logs the transition once).
    fn clear(&mut self) -> bool {
        let was_on = self.handle.take().is_some();
        self.width = 0;
        self.height = 0;
        was_on
    }

    /// Disable the overlay if `handle` is the pushed GUI target (its texture was destroyed).
    fn clear_if(&mut self, handle: u64) -> bool {
        if self.handle == Some(handle) {
            self.clear()
        } else {
            false
        }
    }

    /// Count one recorded composite and return the running count.
    fn note_composite(&mut self) -> u64 {
        self.composites += 1;
        self.composites
    }

    /// Count one skipped composite; `true` when `reason` is new (log it once).
    fn note_skip(&mut self, reason: &str) -> bool {
        self.skips += 1;
        if self.last_skip.as_deref() == Some(reason) {
            return false;
        }
        self.last_skip = Some(reason.to_owned());
        true
    }

    /// Record one rejected push; `true` when `reason` is new (log it once).
    ///
    /// A stale/wrong-kind push repeats every frame while Java is out of sync, so the line is
    /// once per distinct reason rather than once per push.
    fn note_reject(&mut self, reason: &str) -> bool {
        if self.last_reject.as_deref() == Some(reason) {
            return false;
        }
        self.last_reject = Some(reason.to_owned());
        true
    }
}

/// Whether a resource destroyed right now must be deferred.
///
/// Two conditions can keep a destroyed object alive on the GPU: an open list may have recorded
/// a reference to it (the command is not even submitted yet), or the queue fence may not have
/// reached the last submitted value. Only when neither holds is an immediate COM release safe.
fn should_defer_release(open_lists: u32, queue_fence_value: u64, completed: u64) -> bool {
    open_lists > 0 || completed < queue_fence_value
}

/// A destroyed object waiting for the GPU: the handle is kept only for the evidence line.
pub(crate) enum DeferredObject {
    /// A texture/buffer/sampler/texture-view (released through the registry path).
    Resource { handle: u64, object: Object },
    /// A graphics pipeline (the PSO may still be referenced by an open or in-flight list).
    Pipeline {
        handle: u64,
        pipeline: Arc<GraphicsPipeline>,
    },
    /// A compute pipeline (its PSO and per-pipeline descriptor heap may still be referenced).
    ComputePipeline {
        handle: u64,
        pipeline: ComputePipeline,
    },
    /// A timestamp query pool: an open/in-flight list may still contain `EndQuery` references to
    /// the heap, so it is released only after the queue fence covers them.
    QueryPool { handle: u64, pool: QueryPool },
}

// ---------------------------------------------------------------------------
// Render-pass / draw requests (the ABI's parallel arrays, flattened)
// ---------------------------------------------------------------------------

/// One colour attachment requested by `dx12BeginRenderPass`.
///
/// The JNI export carries four parallel arrays; the bridge flattens them into this so the state
/// layer validates handles and mips exactly once per pass, before anything is recorded.
pub(crate) struct ColorPassRequest {
    /// Texture handle; `0` is the `withUnusedColorAttachment` placeholder and is skipped, exactly
    /// like the oracle's `if (!tex) continue` (`dx12_device.cpp:3607-3608`).
    pub(crate) texture: u64,
    /// RTV mip slice (`colorMips[i]`): the texture-atlas level this pass writes.
    pub(crate) mip: u32,
    /// Clear colour when `colorClearFlags[i]` is set; `None` is LOAD.
    pub(crate) clear: Option<[f32; 4]>,
}

/// The depth attachment requested by `dx12BeginRenderPass`.
pub(crate) struct DepthPassRequest {
    /// Depth texture handle (`0` = no depth attachment).
    pub(crate) texture: u64,
    /// DSV mip slice (`depthMip`).
    pub(crate) mip: u32,
    /// Explicit clear value (`depthClearFlag`); `None` is LOAD and keeps the reverse-Z pre-clear.
    pub(crate) clear: Option<f32>,
}

/// The descriptor class one `dx12PushDescriptors` entry fills.
///
/// The ordinals are the ABI's parallel-array `types[i]` (`Dx12Native.dx12PushDescriptors`), which
/// the oracle mapped to a root CBV, a copied texture SRV, a texel/structured buffer SRV or a
/// structured UAV (`dx12_device.cpp:5250-5560`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PushBindingKind {
    /// `0`: root constant-buffer view (`DrawBinding::ConstantBuffer`).
    ConstantBuffer,
    /// `1`, `3`, `4`, `7`: texture SRV copied from a persistent `TextureView`.
    Texture,
    /// `2`: typed (texel) buffer SRV.
    TexelBuffer,
    /// `6`: structured-buffer SRV.
    StructuredBuffer,
    /// `5`: structured-buffer UAV.
    StorageBuffer,
}

/// Decode one `dx12PushDescriptors` type ordinal.
///
/// The oracle's switch accepted 0, 1, 2, 3, 5, 6 and 7 (types 3/7 are texture SRVs with a
/// different static sampler, which the root signature already carries) and rejected everything
/// else. Type 4 (voxel LOD) is texture-shaped too, so it maps to [`PushBindingKind::Texture`].
pub(crate) const fn push_binding_kind(ordinal: i32) -> Option<PushBindingKind> {
    match ordinal {
        0 => Some(PushBindingKind::ConstantBuffer),
        1 | 3 | 4 | 7 => Some(PushBindingKind::Texture),
        2 => Some(PushBindingKind::TexelBuffer),
        6 => Some(PushBindingKind::StructuredBuffer),
        5 => Some(PushBindingKind::StorageBuffer),
        _ => None,
    }
}

/// One flattened `dx12PushDescriptors` entry.
pub(crate) struct PushBindingRequest {
    /// Which descriptor class the entry fills.
    pub(crate) kind: PushBindingKind,
    /// The CBV/texel/structured buffer handle (`0` for a texture entry).
    pub(crate) buffer: u64,
    /// Byte offset of the view, already checked non-negative.
    pub(crate) offset: u64,
    /// View length in bytes (texel/structured entries; ignored for a CBV, as in the oracle).
    pub(crate) length: u64,
    /// `GpuFormat` ordinal (texel buffer) or structure byte stride (structured/UAV entry).
    pub(crate) texel_format: i32,
    /// The `Dx12GpuTextureView` handle (texture entry only).
    pub(crate) view: u64,
}

/// One flattened `dx12DispatchCompute` packed binding (`buffer/offset/count/stride`).
///
/// The Java ABI passes four parallel arrays per binding class; the units are **elements** (the
/// C++ `ComputeBinding`, 693-698): `offset` is the first element and `count` the number of
/// structured records. The bridge validates the values here, so a negative/overflowed Java array
/// becomes one diagnostic string before any D3D12 call.
pub(crate) struct ComputeDispatchBinding {
    /// Registry handle of the structured buffer.
    pub(crate) buffer: u64,
    /// First element (signed Java `int`; validated non-negative before conversion).
    pub(crate) offset: i32,
    /// Element count (signed Java `int`).
    pub(crate) count: i32,
    /// Structure stride in bytes (signed Java `int`; must be positive).
    pub(crate) stride: i32,
}

// ---------------------------------------------------------------------------
// Session: the W2 device plus the two heaps the resource subset uses
// ---------------------------------------------------------------------------

/// The process's D3D12 device, the descriptor heaps W3 resources live in and the command
/// layer's shared fence/deferred-delete state.
pub(crate) struct Session {
    /// Opt-in async GPU pass timing ring (`DX12_GPU_TIMING=1`; see `renderer/docs/GPU-TIMESTAMPS.md`).
    ///
    /// `None` on every shipped/default session: no query heap, no readback buffer and only an
    /// `Option` test at each instrumented pass boundary.
    ///
    /// Declared before `device` so the timestamp heap and readback buffer are released before
    /// `Device::drop` ends the validation session and writes its live-object inventory.
    pub(crate) gpu_timing: Option<GpuPassTimers>,
    pub(crate) device: Device,
    pub(crate) srv_heap: CbvSrvUavHeap,
    pub(crate) sampler_heap: SamplerHeap,
    /// The oracle's single process-wide draw descriptor ring (`gCtx.drawHeap`).
    ///
    /// Since per-encoder ownership became the default, this ring is still allocated at session
    /// creation but is bound only when `DX12_DRAW_HEAP_SHARED=1` opts back into the legacy shared
    /// path. Otherwise each encoder lazily creates its own ring on its first descriptor push.
    pub(crate) draw_heap: Arc<DrawHeap>,
    /// Root signatures shared by every pipeline built from the same plan.
    pub(crate) roots: RootSignatureCache,
    /// Graphics pipelines keyed by `CreateInfo` identity (`PIPELINE.md` §2).
    pub(crate) pipeline_cache: PipelineCache,
    /// Open-list count + highest submitted queue-fence value, cloned by every encoder.
    pub(crate) sync: CommandSync,
    /// The lazily created fullscreen present-blit pipelines, one per back-buffer format.
    ///
    /// The `render_scale != 100` path samples the render-resolution source into the acquired
    /// back buffer (`crate::blit`); the first scaled blit compiles the two shaders and builds the
    /// PSO through the same `PipelineCache`/`RootSignatureCache` the game's pipelines use.
    pub(crate) blit: BlitPipelines,
    /// The `hud_native` GUI overlay pushed by `dx12SetHudOverlay` (the oracle's `gHudTex`).
    ///
    /// Pushed immediately before every `dx12BlitSurface` by `Dx12HudTarget.pushOverlay`; the
    /// blit composites it over the world with a premultiplied-alpha blend (`crate::blit`).
    pub(crate) hud: HudOverlayState,
    /// Objects destroyed while the GPU may still reference them.
    ///
    /// This is [`RetireQueue`] over the registry's own [`DeferredObject`] (not `cmd::Retired`)
    /// so the sampler/texture-view descriptor releases go through the same fence-keyed queue as
    /// textures and buffers; `RetireQueue` is generic exactly for this.
    pub(crate) retire: RetireQueue<DeferredObject>,
    /// The W4.1 ray-tracing scene: CPU section registry plus the BLAS/TLAS state.
    ///
    /// One per session/device. Uploads decode on the calling (chunk-worker) thread and allocate no
    /// GPU object; the render thread's `dx12RtBuildScene` records the BLAS/TLAS builds. The scene
    /// owns its AS buffers and retire tickets, so its GPU resources die with the session.
    pub(crate) rt: redstone_rt::accel::AccelScene,
    /// The W4.3 authored sun-cone mask pipeline (RTPSO + SBT + private descriptor heap).
    ///
    /// `None` until `dx12RtEnsurePipeline`; rebuilt when `rt_sun_angle`/`rt_samples` change.
    pub(crate) rt_mask: Option<redstone_rt::rtpso::MaskPipeline>,
    /// Pipelines retired by a live `rt_sun_angle`/`rt_samples` change.
    ///
    /// The oracle keeps up to 8 (`kRetireDepth`) so an in-flight `DispatchRays` cannot reference a
    /// freed state object; the oldest is dropped when the ring is full.
    pub(crate) rt_mask_retired: Vec<redstone_rt::rtpso::MaskPipeline>,
    /// The Java-side `rt_sun_angle` / `rt_samples` wanted values (applied by the next ensure).
    pub(crate) rt_sun_cone: redstone_rt::rtpso::SunConeConfig,
    /// `dx12RtSetBuiltinMode` (`false` when a shader pack owns the frame).
    pub(crate) rt_builtin_mode: bool,
    /// The W4.4 radiance pipeline (created lazily by `dx12RtDispatchRadiance`).
    pub(crate) rt_radiance: Option<redstone_rt::rtpso::RadiancePipeline>,
    /// Radiance pipelines retired by a live sun-cone change.
    pub(crate) rt_radiance_retired: Vec<redstone_rt::rtpso::RadiancePipeline>,
    /// The W4.5 reflection pipeline (created lazily by `dx12RtDispatchReflections`).
    pub(crate) rt_reflections: Option<redstone_rt::rtpso::ReflectionPipeline>,
    /// The opt-in DXR path-tracing prototype pipeline (`rt_path_trace=1`), created lazily by
    /// `dx12RtDispatchPathTrace` only. Never instantiated by the shipped default.
    pub(crate) rt_path_trace: Option<redstone_rt::rtpso::PathTracePipeline>,
    /// Native-owned RGBA16F outputs for the four-signal path-trace RR dispatch, plus their size.
    pub(crate) rt_path_trace_rr_outputs: Option<([Texture; 4], u32, u32)>,
    /// Scoped dynamic proxy boxes (entities, dropped items, particles, block entities, held
    /// items; up to `rtpso::ENTITY_BOX_CAPACITY` = 64) uploaded by Java only while
    /// `rt_path_trace=1`. Mirrored to the path-trace `t6` diagnostic buffer and handed to `rt`
    /// as main-TLAS proxy cube instances (P-021b/P-021c).
    pub(crate) path_trace_entity_boxes: Vec<f32>,
    /// Content revision of `path_trace_entity_boxes`; bumped only when the sanitized packed
    /// proxy data actually changes so an unchanged per-frame push skips the GPU upload.
    pub(crate) path_trace_entity_revision: u64,
    /// Reusable CPU payload for the path-trace light list + camera-centred candidate grid.
    /// Rebuilt in place only when the light-store revision or exact camera position changes.
    pub(crate) path_trace_light_cache: redstone_rt::lights::LightGridCache,
    /// Last `Dx12GpuTextureView` handle pushed by `dx12RtPathTraceSetAtlasSrv` (0 = none). The
    /// handle is resolved to its persistent SRV at dispatch time; a stale/closed view simply
    /// resolves to `None` and keeps the block-average fallback.
    pub(crate) path_trace_atlas_view: u64,
    /// Last atlas view handle that produced the one-shot native binding evidence line.
    pub(crate) path_trace_atlas_logged: u64,
    /// One-shot warning for a non-zero atlas handle that did not resolve to a texture SRV.
    pub(crate) path_trace_atlas_warned: bool,
    /// Pending LabPBR `_s` sidecar atlas bytes pushed by `dx12RtPathTraceSetLabPbrAtlases`
    /// (RGBA8 row-major, `path_trace_labpbr_width * height * 4` bytes). `None` = no atlas.
    pub(crate) path_trace_labpbr_specular: Option<Vec<u8>>,
    /// Pending LabPBR `_n` sidecar atlas bytes (same layout/size as the `_s` atlas).
    pub(crate) path_trace_labpbr_normal: Option<Vec<u8>>,
    /// Width/height shared by the pending LabPBR sidecar atlases.
    pub(crate) path_trace_labpbr_width: u32,
    pub(crate) path_trace_labpbr_height: u32,
    /// Generation bumped on every `dx12RtPathTraceSetLabPbrAtlases` call; the path-trace pipeline
    /// uploads the pending bytes once when its own generation differs (never per frame).
    pub(crate) path_trace_labpbr_generation: u64,
    /// Generation already uploaded/logged by the native pipeline (evidence de-dup).
    pub(crate) path_trace_labpbr_logged_generation: u64,
    /// Whether the last upload attempt failed (rate-limits the warning to one line).
    pub(crate) path_trace_labpbr_warned: bool,
    /// The `rt_lighting` latch pushed by `dx12RtxLightingConfigure`.
    pub(crate) rt_lighting_mode: bool,
    /// The W4.7 shared G-buffer guide set (`dx12RtGbufferConfigure/Frame/Status`).
    pub(crate) gbuffer: redstone_rt::gbuffer::GbufferRuntime,
    /// The true surface-class mask (`rt_surface_class.hlsl`) the G-buffer can consume at `t10`.
    ///
    /// A Rust-owned primary-coverage pass: one ray for the reversed-Z far band decides whether a
    /// far texel is terrain (real depth, real shadow) or sky/cloud (neutral). **Opt-in, default
    /// off** (`DX12_RT_SURFACE_CLASS=1`; the previous-depth fix is the separate
    /// `DX12_RT_PREV_DEPTH=1`): enabled it regressed the all-on static wall parity gate, so the
    /// default keeps the G-buffer's `depth <= 3e-4` rule and never dispatches this pass. When
    /// enabled but the pass skips (no TLAS) or fails, the G-buffer falls back to that depth rule
    /// and reports `class=MISSING`; with the switch off it reports `class=OFF(depth-rule)`.
    pub(crate) rt_surface_class: redstone_rt::surface_class::SurfaceClassRuntime,
    /// The W4.8 hand denoiser (`dx12RtHandDenoiseConfigure/Dispatch/Status`).
    pub(crate) hand_denoise: redstone_rt::hand_denoise::HandDenoiseRuntime,
    /// The depth texture the last mask dispatch received (the W4.7 ABI passes no depth handle).
    ///
    /// `dx12RtDispatch` already resolves the Java depth view to its backing texture every frame,
    /// before the G-buffer pass runs, so remembering that handle gives the guide/denoise passes
    /// the same real depth the mask uses without a Java signature change. A stale handle (resize)
    /// resolves to `None` and the guide line reports `depth=MISSING`.
    pub(crate) rt_depth: Option<u64>,
    /// W4.10 block-light store (`dx12RtxLightsConfigure/Set/Count`), consumed by the radiance pass.
    pub(crate) lights: redstone_rt::lights::LightStore,
    /// W5.2 shared frame capture (98-float camera block → R32F depth + R16G16F camera MVs).
    pub(crate) capture: redstone_ffx::capture::FrameCapture,
    /// Capture frame id already prepared for AMD Frame Generation this frame.
    ///
    /// `PrepareV2` must run once per rendered frame; a second blit in the same frame (or a retry)
    /// must not advance the FG `frameID` again.
    pub(crate) fg_prepared_frame: Option<u64>,
    /// Last distinct live-FG prepare failure (logged once).
    pub(crate) fg_prepare_log: Option<String>,
    /// W5.3c present-callback HUD state (shadow ring, HUD PSO, counters), created on the first
    /// frame that has a pushed GUI overlay while FG is live. Boxed so FFX's callback holds a
    /// stable pointer to it.
    pub(crate) fg_hud: Option<Box<crate::fg_hud::FgHudState>>,
    /// Last distinct FG-HUD setup failure (logged once; the blit composite stays active).
    pub(crate) fg_hud_log: Option<String>,
    /// `DX12_FG_HUD` route, resolved once (env is static for the process).
    pub(crate) fg_hud_route: Option<redstone_ffx::framegen::hud::HudRoute>,
    /// W5.2 display-resolution FSR4 outputs (one per command-list slot).
    pub(crate) fsr4_outputs: Fsr4OutputRing,
    /// Last stored light count that produced a `[dx12-rtx] lights buffer` evidence line.
    pub(crate) last_light_count: usize,
}

impl Session {
    /// Create the device and its heaps. The device comes from the same `DeviceConfig::from_env`
    /// path as `device_smoke_test`, so `DX12_DEBUG_LAYER` / `DX12_DEBUG_GPU_VALIDATION` /
    /// `DX12_DRED` keep their meaning.
    fn create() -> Result<Self, BridgeError> {
        let device = Device::create(DeviceConfig::from_env())
            .map_err(|source| BridgeError::Device { source })?;
        let srv_heap =
            CbvSrvUavHeap::create(&device).map_err(|source| BridgeError::Descriptor {
                kind: "create CBV/SRV/UAV heap",
                source,
            })?;
        let sampler_heap =
            SamplerHeap::create(&device).map_err(|source| BridgeError::Descriptor {
                kind: "create sampler heap",
                source,
            })?;
        let draw_heap =
            Arc::new(
                DrawHeap::oracle(&device).map_err(|source| BridgeError::Pipeline {
                    kind: "create draw descriptor ring",
                    source,
                })?,
            );
        evidence(format!(
            "[dx12-native] session created: adapter=\"{}\" FL={} queue=direct srv_heap={} \
             slots sampler_heap={} slots draw_heap={} slots",
            device.adapter_info().name,
            feature_level_text(device.caps().feature_level),
            srv_heap.capacity(),
            sampler_heap.capacity(),
            draw_heap.slots()
        ));
        counter!("native.session.created").inc();
        // W2 PSO persistence: an OS-runtime pipeline library keyed by PipelineKey; an
        // unsupported/disabled/unwritable cache degrades to the in-memory identity cache.
        let pipeline_cache = PipelineCache::with_persistent_library(&device);
        // 2026-12-14 guide-depth fixes are opt-in (default off; see `GuideDepthPolicy`): the
        // surface-class mask regressed the all-on static wall parity gate, so both switches are
        // read once here from DX12_RT_SURFACE_CLASS / DX12_RT_PREV_DEPTH.
        let mut gbuffer = redstone_rt::gbuffer::GbufferRuntime::new();
        gbuffer.set_depth_policy(redstone_rt::gbuffer::GuideDepthPolicy::from_env());
        // 2026-12-14 RT-composite opt-in (`DX12_RT_COMPOSITE=1`, default off): the G-buffer
        // writes AMD's normalized material id/3 and the foliage flag instead of the raw water id.
        // Read once per session, matching the FFX direct-diffuse switch on the same variable.
        gbuffer.set_rt_composite(redstone_shaders::options::rt_composite_enabled());
        let gpu_timing = if gpu_timing_requested() {
            match GpuPassTimers::create(&device) {
                Ok(timers) => {
                    evidence(format!(
                        "[dx12-native] gpu timing enabled (DX12_GPU_TIMING=1): {}",
                        timers.summary()
                    ));
                    Some(timers)
                }
                Err(error) => {
                    redstone_diag::log(
                        Level::Warn,
                        format!(
                            "[dx12-native] gpu timing requested but unavailable; timing stays \
                             disabled: {error}"
                        ),
                    );
                    None
                }
            }
        } else {
            None
        };
        Ok(Self {
            device,
            gpu_timing,
            srv_heap,
            sampler_heap,
            draw_heap,
            roots: RootSignatureCache::new(),
            pipeline_cache,
            sync: CommandSync::new(),
            blit: BlitPipelines::default(),
            hud: HudOverlayState::default(),
            retire: RetireQueue::new(),
            rt: redstone_rt::accel::AccelScene::new(),
            rt_mask: None,
            rt_mask_retired: Vec::new(),
            rt_sun_cone: redstone_rt::rtpso::SunConeConfig::default(),
            rt_builtin_mode: false,
            rt_radiance: None,
            rt_radiance_retired: Vec::new(),
            rt_reflections: None,
            rt_path_trace: None,
            rt_path_trace_rr_outputs: None,
            path_trace_entity_boxes: Vec::new(),
            path_trace_entity_revision: 0,
            path_trace_light_cache: redstone_rt::lights::LightGridCache::new(),
            path_trace_atlas_view: 0,
            path_trace_atlas_logged: 0,
            path_trace_atlas_warned: false,
            path_trace_labpbr_specular: None,
            path_trace_labpbr_normal: None,
            path_trace_labpbr_width: 0,
            path_trace_labpbr_height: 0,
            path_trace_labpbr_generation: 0,
            path_trace_labpbr_logged_generation: 0,
            path_trace_labpbr_warned: false,
            rt_lighting_mode: false,
            gbuffer,
            rt_surface_class: redstone_rt::surface_class::SurfaceClassRuntime::new(),
            hand_denoise: redstone_rt::hand_denoise::HandDenoiseRuntime::new(),
            rt_depth: None,
            lights: redstone_rt::lights::LightStore::new(),
            capture: redstone_ffx::capture::FrameCapture::default(),
            fg_prepared_frame: None,
            fg_prepare_log: None,
            fg_hud: None,
            fg_hud_log: None,
            fg_hud_route: None,
            fsr4_outputs: Fsr4OutputRing::default(),
            last_light_count: usize::MAX,
        })
    }

    /// Composite the pushed `hud_native` overlay over the frame the world blit just recorded.
    ///
    /// The caller (`Bridge::blit_surface`) runs this *after* the world present — the scaled
    /// sampling blit or the exact-size copy — has left the acquired back buffer in `COMMON`, and
    /// before Java submits/presents. That is the oracle's ordering
    /// (`dx12_surface.cpp:1681-1715`: the HUD draw runs after the world draw and before
    /// `RENDER_TARGET -> PRESENT`), so the back buffer is written world-first, overlay-second,
    /// and presented last.
    ///
    /// Every failure is **fail-soft**, exactly like the oracle's `composite skipped` branch: the
    /// export is `void`, Java pushes again next frame, and a missing overlay must never abort a
    /// frame or clear the world image. The reason is logged once per distinct cause
    /// (`gHudLastError`) and counted (`native.surface.hud.skipped`).
    #[allow(clippy::too_many_arguments)]
    fn compose_hud_overlay(
        &mut self,
        objects: &HandleTable<Object>,
        context: &mut CommandContext,
        timing_key: u64,
        back_buffer: &blit::ScaledBackBuffer<'_>,
        target: DXGI_FORMAT,
        world_path: &'static str,
        hdr: bool,
        paper_white_nits: u32,
    ) {
        let Some(handle) = self.hud.handle() else {
            return;
        };
        // Generation/kind check at use: the handle may have died since the push (a resize
        // destroys the GUI target between frames). The oracle's raw pointer would be UB here.
        let overlay = match objects.get(handle) {
            Ok(object) => match as_texture(object, handle) {
                Ok(texture) => texture,
                Err(error) => {
                    let reason = error.to_string();
                    log_hud_skip(&mut self.hud, &reason);
                    return;
                }
            },
            Err(error) => {
                let reason = error.to_string();
                log_hud_skip(&mut self.hud, &reason);
                return;
            }
        };
        if overlay.is_volume() || overlay.usage().cubemap_compatible() {
            log_hud_skip(
                &mut self.hud,
                "a volume/cubemap overlay cannot be sampled by the 2D composite shader",
            );
            return;
        }
        let Session {
            device,
            pipeline_cache,
            roots,
            blit: blit_pipelines,
            hud,
            gpu_timing,
            ..
        } = self;
        // HDR10 back buffers take the oracle's `psoHdrHud`: de-premultiply -> PQ -> re-premultiply
        // so the same `(ONE, INV_SRC_ALPHA)` over-blend stays valid. The SDR variant is
        // byte-identical to the W3 composite.
        let variant = BlitVariant::hud(hdr);
        let values = BlitParamValues::for_variant(variant, paper_white_nits, 0.0, 0, 0);
        let pipeline =
            match blit_pipelines.pipeline_for(device, pipeline_cache, roots, target, variant) {
                Ok(pipeline) => pipeline,
                Err(error) => {
                    let reason = error.to_string();
                    log_hud_skip(hud, &reason);
                    return;
                }
            };
        gpu_pass_begin(
            gpu_timing,
            device,
            context,
            timing_key,
            GpuPass::HudComposite,
        );
        let composited = blit::record_hud_composite(
            context,
            device,
            blit_pipelines,
            &pipeline,
            overlay,
            back_buffer,
            variant,
            values,
        );
        gpu_pass_end(gpu_timing, context, timing_key, GpuPass::HudComposite);
        match composited {
            Ok(()) => {
                let composites = hud.note_composite();
                let (hud_width, hud_height) = hud.size();
                // The oracle logs the first three composites, then every 600th: the per-frame
                // line stays off the hot path while the first frames prove the path end-to-end.
                // The field order is the porting contract's
                // (`PORTING-MANIFEST-support.md` §5: `hud=… backbuf=… world=… blend=premult-alpha`);
                // `world=direct` means no upscaler ran in front of the composite, `path=` names
                // the world-present branch that wrote the back buffer, and `pq=` says which
                // transfer the overlay used.
                if composites <= 3 || composites % 600 == 0 {
                    evidence(format!(
                        "[dx12-hud] composite ok #{composites}: hud={hud_width}x{hud_height} \
                         backbuf={}x{} world=direct blend=premult-alpha path={world_path} \
                         pq={}",
                        back_buffer.width,
                        back_buffer.height,
                        u8::from(hdr),
                    ));
                }
            }
            Err(error) => {
                let reason = error.to_string();
                log_hud_skip(hud, &reason);
            }
        }
    }

    // -- Frame Generation present-callback HUD (W5.3c) ----------------------

    /// The `DX12_FG_HUD` route (`callback` default, `off`/`0`/`blit`, `ui`).
    fn fg_hud_route(&mut self) -> redstone_ffx::framegen::hud::HudRoute {
        *self.fg_hud_route.get_or_insert_with(|| {
            redstone_ffx::framegen::hud::route_from_env(
                std::env::var("DX12_FG_HUD").ok().as_deref(),
            )
        })
    }

    /// Whether the present callback owns the HUD with the configured route.
    ///
    /// `ui` (the swapchain `uiResource` registration) is not implemented in this milestone; it
    /// degrades to the blit composite with one honest log instead of silently presenting no HUD.
    pub(crate) fn fg_hud_callback_route(&mut self) -> bool {
        match self.fg_hud_route() {
            redstone_ffx::framegen::hud::HudRoute::Callback => true,
            redstone_ffx::framegen::hud::HudRoute::Blit => false,
            redstone_ffx::framegen::hud::HudRoute::Ui => {
                let line =
                    "[dx12-fg] DX12_FG_HUD=ui is not implemented in this milestone; the blit \
                            composites the HUD (set DX12_FG_HUD=callback)"
                        .to_owned();
                if self.fg_hud_log.as_deref() != Some(&line) {
                    evidence(&line);
                    self.fg_hud_log = Some(line);
                }
                false
            }
        }
    }

    /// Create (first frame) and arm the FG HUD callback state for the pushed GUI overlay.
    ///
    /// Runs on the render thread under the bridge lock. Returns `true` when the callback route is
    /// healthy; any failure leaves the blit composite in charge (one log per distinct reason).
    fn ensure_framegen_hud(
        &mut self,
        objects: &HandleTable<Object>,
        target: DXGI_FORMAT,
        paper_white_nits: u32,
    ) -> bool {
        if !self.fg_hud_callback_route() {
            return false;
        }
        // HDR10 uses the `psoHdrHud` variant and a PQ arming self-test (`amd_fg.cpp:1171-1199`);
        // the SDR route stays byte-identical to W5.3c.
        let hdr = target == DXGI_FORMAT_R10G10B10A2_UNORM;
        let Some(hud) = self.hud.handle() else {
            return false;
        };
        let Some(overlay) = objects
            .get(hud)
            .ok()
            .and_then(|object| as_texture(object, hud).ok())
        else {
            return false;
        };
        if overlay.is_volume() || overlay.usage().cubemap_compatible() {
            return false;
        }
        if self.fg_hud.is_none() {
            evidence("[dx12-fg] HUD setup: creating present-callback state");
            let pipeline = match self.blit.pipeline_for(
                &self.device,
                &mut self.pipeline_cache,
                &mut self.roots,
                target,
                BlitVariant::hud(hdr),
            ) {
                Ok(pipeline) => pipeline,
                Err(error) => {
                    self.log_fg_hud_setup(&format!("HUD PSO: {error}"));
                    return false;
                }
            };
            match crate::fg_hud::FgHudState::new(
                &self.device,
                pipeline,
                hdr,
                paper_white_nits as f32,
            ) {
                Ok(state) => {
                    self.fg_hud = Some(state);
                    self.fg_hud_log = None;
                    evidence("[dx12-fg] HUD setup: present-callback state created");
                }
                Err(error) => {
                    self.log_fg_hud_setup(&format!("callback state: {error}"));
                    return false;
                }
            }
        }
        let Some(state) = self.fg_hud.as_mut() else {
            return false;
        };
        if state.composites_hud() {
            return true;
        }
        if let Err(error) = state.arm(&self.device) {
            self.log_fg_hud_setup(&format!("arm self-test: {error}"));
            return false;
        }
        evidence("[dx12-fg] HUD setup: present-callback route armed");
        true
    }

    /// Copy the pushed GUI target into the next shadow slot and return the FFX callback
    /// registration for this frame's `PrepareV2` configure.
    ///
    /// `None` means the callback must not be registered this frame (route not armed/failed, no
    /// overlay, or the copy failed) — the blit's pre-interpolation HUD is then the only HUD.
    pub(crate) fn framegen_hud_copy(
        &mut self,
        context: &mut CommandContext,
        objects: &HandleTable<Object>,
    ) -> Option<PresentCallback> {
        if !self.fg_hud_callback_route() {
            return None;
        }
        let state = self.fg_hud.as_mut()?;
        if !state.composites_hud() {
            return None;
        }
        let handle = self.hud.handle()?;
        let overlay = objects
            .get(handle)
            .ok()
            .and_then(|object| as_texture(object, handle).ok())?;
        if overlay.is_volume() || overlay.usage().cubemap_compatible() {
            return None;
        }
        if let Err(error) = state.ensure_shadows(&self.device, overlay) {
            let line = format!("[dx12-fg] HUD shadow ring: {error}; blit composite stays active");
            if self.fg_hud_log.as_deref() != Some(&line) {
                evidence(&line);
                self.fg_hud_log = Some(line);
            }
            return None;
        }
        match state.record_shadow_copy(context, overlay) {
            Ok(_) => state.callback_config(),
            Err(error) => {
                let line = format!(
                    "[dx12-fg] HUD shadow copy failed: {error}; blit composite stays active for \
                     this frame"
                );
                if self.fg_hud_log.as_deref() != Some(&line) {
                    evidence(&line);
                    self.fg_hud_log = Some(line);
                }
                None
            }
        }
    }

    fn log_fg_hud_setup(&mut self, reason: &str) {
        let line = format!(
            "[dx12-fg] present-callback HUD unavailable ({reason}); the blit composite keeps the \
             HUD"
        );
        if self.fg_hud_log.as_deref() != Some(&line) {
            evidence(&line);
            self.fg_hud_log = Some(line);
        }
    }
}

// ---------------------------------------------------------------------------
// Bridge
// ---------------------------------------------------------------------------

/// The path tracer's indirect-diffuse target recorded by the last successful
/// `dx12RtDispatchPathTrace`, consumed by the next `dx12NrcFrame` on the same command list.
///
/// This is the hand-off for the F-013-A path-trace -> Radiance Caching bridge without adding a
/// JNI export: the driver already passes the signal's texture handle to the path-trace dispatch
/// and calls `dx12NrcFrame` right after it on the same render frame.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PathTraceIndirectSource {
    pub(crate) handle: u64,
    pub(crate) width: u32,
    pub(crate) height: u32,
}

/// The mutable process-wide state every export touches.
#[derive(Default)]
pub(crate) struct Bridge {
    pub(crate) session: Option<Session>,
    pub(crate) objects: HandleTable<Object>,
    pub(crate) encoders: HandleTable<CommandEncoder>,
    /// Timestamp query pools (`dx12CreateQueryPool` … `dx12DestroyQueryPool`).
    queries: HandleTable<QueryPool>,
    /// Graphics pipelines created by `dx12CreateGraphicsPipeline`.
    pub(crate) pipelines: HandleTable<PipelineEntry>,
    /// Compute pipelines created by `dx12CreateComputePipeline` (the P69 LOD/shader-pack path).
    compute_pipelines: HandleTable<ComputePipelineEntry>,
    /// One-shot evidence that the compute dispatch export reached a real `Dispatch`.
    compute_dispatch_logged: bool,
    /// Last distinct dispatch diagnostic, so a per-frame failure logs once, not every frame.
    compute_dispatch_last_error: Option<String>,
    /// HWND-bound surfaces (`dx12CreateSurface` … `dx12DestroySurface`).
    surfaces: HandleTable<Surface>,
    /// Most recently created surface, so `dx12SurfacePresentModes` can answer with the tearing
    /// capability of the swapchain Java just created (the JNI call has no surface argument).
    last_surface: Option<u64>,
    /// The oracle's `gActiveSurface`: set by a successful `configure`, cleared by `destroy`.
    ///
    /// It is what `dx12GetActiveSurfaceHandle` returns and where a submit records its
    /// per-back-buffer fence value (the oracle reads `getActiveSurface()` in
    /// `submitCommandList`, `dx12_device.cpp:2816-2824`).
    active_surface: Option<u64>,
    /// W5.1 FSR4 runtime: config, ffx library/context, provider/version/status.
    ///
    /// It is deliberately independent of [`Session`]: Java may push
    /// `dx12Fsr4SetConfig` before the device exists, and `dx12Fsr4IsActive` must answer `false`
    /// without creating a device.
    fsr4: redstone_ffx::upscale::Fsr4Runtime,
    /// W5.3 Frame Generation runtime: config/gate latch, provider probe, status.
    ///
    /// Like [`Self::fsr4`] it lives outside [`Session`] so `dx12SetAmdFgConfig` works before the
    /// device exists. Once a surface adopts the FFX-created FI swapchain, `is_active()` is true
    /// and every blit prepares the next interpolated frame (`docs/FFX.md` §6.5).
    framegen: redstone_ffx::framegen::FramegenRuntime,
    /// W5 Ray Regeneration runtime: config, denoiser library/context, provider/status.
    ///
    /// Independent of [`Session`] for the same reason as FSR4/FG: `dx12RtDenoiseConfigure` is
    /// pushed before a device exists, and `dx12RtDenoiseStatus` must answer honestly without one.
    /// The synthetic smoke test is the only path that creates a context in this milestone; it
    /// destroys that context before returning, so it cannot flip `is_active` for the live path.
    rayregen: redstone_ffx::rayregen::RayRegenRuntime,
    /// Dedicated four-signal Ray Regeneration runtime for the opt-in path-tracing preview
    /// (`rt_path_trace=1`). Kept separate from the shipped direct-diffuse runtime so the two
    /// signal sets can coexist in one frame without recreating each other's context.
    rayregen_path_trace: redstone_ffx::rayregen::RayRegenRuntime,
    /// Last camera/jitter passed to the shipped RR route; reused by the path-trace RR dispatch
    /// (the path-trace ABI call carries only camera position, not the full 86-float block).
    last_denoise_camera: Option<redstone_ffx::rayregen::RtDenoiseCamera>,
    last_denoise_jitter: (f32, f32),
    /// W5 Radiance Caching runtime: config, NRC 0.9.0 provider/context, worker prewarm and the
    /// five contract-bound provider buffers.
    ///
    /// Independent of [`Session`] for the same reason as FSR4/FG/RR: Java pushes
    /// `dx12NrcConfigure` before the window/device exists (`Dx12RtShadowDriver`), and
    /// `dx12NrcStatus` must answer honestly without one. `dx12NrcPrewarm`/`dx12NrcEnsure` do need
    /// the session device and refuse without it.
    radiance_cache: NrcRuntime,
    /// One-shot evidence that `dx12NrcPrewarm`/`dx12NrcEnsure` ran without a device.
    radiance_cache_no_device_logged: bool,
    /// Last distinct `dx12NrcEnsure` failure, so a persistent error logs once, not per frame.
    radiance_cache_ensure_error: Option<String>,
    /// One-shot evidence that `dx12NrcFrame` is deferred in this milestone.
    radiance_cache_frame_logged: bool,
    /// Path-trace indirect-diffuse signal of the frame just dispatched, if any. Set by a
    /// successful `dx12RtDispatchPathTrace`, consumed (`take`) by the next `dx12NrcFrame`, and
    /// cleared by any new path-trace dispatch so the hybrid route can never read a stale target.
    path_trace_indirect: Option<PathTraceIndirectSource>,
    /// One-shot evidence that a live NRC frame consumed the path-trace indirect bridge.
    path_trace_bridge_logged: bool,
    /// The surface currently presenting through the FFX-created FI swapchain.
    ///
    /// Only one surface can own the (single) FG swapchain/context pair. Cleared when the surface is
    /// destroyed or reconfigured back to its own swapchain.
    fg_surface: Option<u64>,
    /// The last distinct live-FG attach failure, so a fallback logs once instead of per frame.
    fg_attach_log: Option<String>,
    /// Throttle for the `[dx12-fg] stats` evidence line (the oracle logs every ~5 s).
    fg_stats_last: Option<std::time::Instant>,
    /// W5.2 blit/present path counters and latches.
    fsr4_path: Fsr4PathState,
    /// The `dx12SetUpscaleParams` push (CAS fallback predicate + FSR4 dispatch sharpening).
    upscale_params: UpscaleParams,
    /// Last logged `dx12BlitSurface` present mode, so a CAS/HDR10 change emits one line and the
    /// per-frame path stays quiet.
    blit_mode_log: Option<String>,
    /// The `dx12Fsr4SetPresentInputs` push (recorded; present dispatch still deferred).
    fsr4_present_inputs: Fsr4PresentInputs,
    /// The last `dx12SetHdrConfig` push, already resolved through `DX12_HDR` /
    /// `DX12_HDR_PAPER_WHITE` exactly like `hdrSetConfig`.
    ///
    /// `None` means Java has not pushed yet; surface creation falls back to
    /// `HdrConfig::from_env(0, 203)` so an automation-only `DX12_HDR=2` run keeps working. The
    /// push stores the config here and applies it to every live surface (their next `configure`
    /// recreates the swapchain when the format decision changed, because the swapchain format is
    /// fixed at creation).
    hdr_config: Option<HdrConfig>,
    /// One-shot evidence that `dx12Fsr4IsAvailable` was called without a device.
    fsr4_no_device_logged: bool,
    /// Ray Regeneration live failures (first + every 600th, like the frozen host).
    rayregen_failures: u64,
    /// Last distinct Ray Regeneration live failure, so a persistent gap logs once.
    rayregen_last_failure: Option<String>,
    /// First successful capture line.
    capture_logged: bool,
    /// First `dx12DlssCaptureFrame` call line (entry diagnostics).
    capture_call_logged: bool,
    /// Last `dx12DlssBeginFrame` active state logged (first call and toggles).
    capture_begin_logged: Option<bool>,
    /// Last distinct capture failure, so a persistent gap logs once.
    capture_last_error: Option<String>,
}

// SAFETY: every access to a `Bridge` (and therefore to its COM interfaces, the mapped buffer
// pointers they own, the command contexts, the pipeline/root-signature caches and the handle
// tables) goes through `Mutex<Bridge>`, which is the only owner of the value. D3D12 objects are
// free-threaded for creation, use and release; the one raw pointer field (`Buffer::mapped_base`)
// is only read under that same lock, except for the memory a `dx12MapBuffer` returns to Java,
// whose lifetime the ABI already makes the caller's responsibility (`renderer/docs/ABI.md`,
// ByteBuffer note). The auto-trait is absent only because `windows` interfaces wrap a
// `NonNull`; serializing access restores the guarantee.
unsafe impl Send for Bridge {}

impl Bridge {
    fn ensure_session(&mut self) -> Result<&Session, BridgeError> {
        if self.session.is_none() {
            self.session = Some(Session::create()?);
        }
        self.session.as_ref().ok_or(BridgeError::NotInitialized)
    }

    /// Create-or-reuse the session, returning it mutably (the RT scene lives in it).
    fn ensure_session_mut(&mut self) -> Result<&mut Session, BridgeError> {
        if self.session.is_none() {
            self.session = Some(Session::create()?);
        }
        self.session.as_mut().ok_or(BridgeError::NotInitialized)
    }

    fn session(&self) -> Result<&Session, BridgeError> {
        self.session.as_ref().ok_or(BridgeError::NotInitialized)
    }

    /// Release every GPU object this process bridge owns and drop the session.
    ///
    /// [`BRIDGE`] is a `OnceLock`, so nothing drops it when the process exits: a validation
    /// session would never see `[val-session] end` and the debug layer would print its
    /// process-exit live-object inventory instead (GPU run `RUN-20261214-141420-d69ea3` failed
    /// 17 native probes with `session 1: incomplete` although every one of them passed). ABI v1
    /// has no device-teardown export (`renderer/docs/JNI-BRIDGE.md` §5 item 11), so this is the
    /// GPU probes' explicit teardown; it is also what a future `dx12DestroyDevice` would call.
    ///
    /// The object/encoder/surface tables are dropped before the session on purpose: the device's
    /// `Drop` writes the validation inventory and the `[val-session] end` line, and releasing the
    /// resources first keeps that inventory honest instead of reporting them as live.
    #[cfg(test)]
    fn release_probe_gpu_state(&mut self) {
        self.surfaces = HandleTable::default();
        self.queries = HandleTable::default();
        self.pipelines = HandleTable::default();
        self.compute_pipelines = HandleTable::default();
        self.active_surface = None;
        self.objects = HandleTable::default();
        self.encoders = HandleTable::default();
        // Last: `Device::drop` ends the validation session (inventory + `[val-session] end`).
        self.session = None;
    }

    // -- device queries ----------------------------------------------------

    /// `dx12CreateDevice`: create (or reuse) the session, run the oracle's resource self-test and
    /// return the probe line Java logs.
    fn create_device_probe(&mut self) -> Result<String, BridgeError> {
        let reused = self.session.is_some();
        self.ensure_session()?;
        let self_test = self.resource_self_test()?;
        let session = self.session()?;
        let adapter = session.device.adapter_info().name.clone();
        let feature_level = feature_level_text(session.device.caps().feature_level);
        evidence(format!(
            "[dx12-native] createDevice: adapter=\"{adapter}\" FL={feature_level} session={} \
             self_test=ok",
            if reused { "reused" } else { "created" }
        ));
        Ok(format!(
            "{adapter} (D3D_FEATURE_LEVEL_{feature_level}); {self_test}; abi=2"
        ))
    }

    /// `dx12GetCapabilities`: the oracle's `deviceCapabilities()` line, zeros before a device.
    fn capabilities(&self) -> String {
        match &self.session {
            Some(session) => session.device.caps().capabilities(),
            None => ZERO_CAPABILITIES.to_owned(),
        }
    }

    /// `dx12GetTimestampFrequency`: 0 until the device exists, like the oracle's `gCtx` field.
    fn timestamp_frequency(&self) -> u64 {
        self.session
            .as_ref()
            .map_or(0, |session| session.device.timestamp_frequency())
    }

    // -- FSR4 (W5.1) -------------------------------------------------------

    /// `dx12Fsr4IsAvailable`: load the signed runtime and create the capability context.
    ///
    /// Semantics follow the oracle (`fsr4IsAvailable:776-808`): a DLL-only check is not enough;
    /// availability means "the device can create an FSR4 context". The runtime logs one
    /// `[dx12-fsr] available=…` line per distinct outcome and never throws.
    fn fsr4_is_available(&mut self) -> bool {
        let Bridge {
            session,
            fsr4,
            fsr4_no_device_logged,
            ..
        } = self;
        let Some(session) = session.as_ref() else {
            if !*fsr4_no_device_logged {
                *fsr4_no_device_logged = true;
                evidence(
                    "[dx12-fsr] available=0 active=0 reason=no D3D12 device \
                     (dx12Fsr4IsAvailable is called after dx12CreateDevice)",
                );
            }
            return false;
        };
        fsr4.probe(session.device.raw_device())
    }

    /// `dx12Fsr4IsActive`: enabled **and** a context exists; no probe side effects.
    fn fsr4_is_active(&self) -> bool {
        self.fsr4.is_active()
    }

    /// `dx12GetFsr4Status`: the one-line settings/evidence string.
    fn fsr4_status(&self) -> String {
        self.fsr4.status_text()
    }

    /// `dx12Fsr4SetConfig`: the runtime clamps quality and logs only on change.
    fn fsr4_set_config(&mut self, enabled: bool, quality: i32) {
        self.fsr4.set_config(enabled, quality);
    }

    /// `dx12FfxSetProviderTuning`: store/clear one FSR4 or Ray Regeneration override.
    ///
    /// The override is applied when the provider context is next created (the status line says
    /// so explicitly). `value` NaN clears the override; no provider call is made here.
    fn set_ffx_provider_tuning(
        &mut self,
        effect: i32,
        key: i32,
        value: f32,
    ) -> Result<(), FfxError> {
        use redstone_ffx::provider_tuning::{FFX_TUNING_EFFECT_FSR4, FFX_TUNING_EFFECT_RR};
        let value = if value.is_nan() { None } else { Some(value) };
        match effect {
            FFX_TUNING_EFFECT_FSR4 => self.fsr4.set_provider_tuning(key, value),
            FFX_TUNING_EFFECT_RR => {
                self.rayregen_path_trace.set_provider_tuning(key, value)?;
                self.rayregen.set_provider_tuning(key, value)
            }
            other => Err(FfxError::Argument {
                message: format!(
                    "FFX provider tuning effect {other} is unknown (0 = FSR4, 1 = RayRegen)"
                ),
            }),
        }
    }

    /// `dx12Fsr4SetPresentInputs`: record the push once per change.
    fn fsr4_set_present_inputs(
        &mut self,
        depth: u64,
        motion_vectors: u64,
        width: i32,
        height: i32,
    ) {
        let changed = depth != self.fsr4_present_inputs.depth
            || motion_vectors != self.fsr4_present_inputs.motion_vectors
            || width.max(0) as u32 != self.fsr4_present_inputs.render_width
            || height.max(0) as u32 != self.fsr4_present_inputs.render_height;
        let next = Fsr4PresentInputs {
            depth,
            motion_vectors,
            render_width: width.max(0) as u32,
            render_height: height.max(0) as u32,
            pushes: self.fsr4_present_inputs.pushes.saturating_add(1),
        };
        if changed {
            evidence(format!(
                "[dx12-fsr] present inputs pushed: depth=0x{:016X} mv=0x{:016X} render={}x{} \
                 (recorded; used as the depth-only fallback when no frame capture exists)",
                next.depth, next.motion_vectors, next.render_width, next.render_height
            ));
        }
        self.fsr4_present_inputs = next;
    }

    // -- Ray Regeneration (W5) ---------------------------------------------

    /// `dx12RtDenoiseConfigure`: record the clamped config and reset history on a change.
    fn rt_denoise_set_config(&mut self, enabled: bool, signal: i32, penumbra_tenths: i32) {
        self.rayregen.set_config(enabled, signal, penumbra_tenths);
    }

    /// `dx12RtDenoiseStatus`: one line, never claiming a context that does not exist.
    fn rt_denoise_status(&self) -> String {
        self.rayregen.status_text()
    }

    /// `dx12RtDenoiseSmokeTest`: run the synthetic prepare/dispatch/readback probe.
    ///
    /// Mirrors the frozen host's offscreen self-test (`rtDenoiseSmokeTest`), except that it does
    /// **not** create a device implicitly: the probe runs on the existing session device and
    /// returns an honest "not run" line otherwise. Its context is destroyed before returning.
    fn rt_denoise_smoke_test(&mut self) -> String {
        let Bridge {
            session, rayregen, ..
        } = self;
        let Some(session) = session.as_ref() else {
            return "RayRegen smoke: not run (no D3D12 device; call dx12CreateDevice first)"
                .to_owned();
        };
        match redstone_ffx::rayregen::run_synthetic_probe(&session.device) {
            Ok(summary) => {
                rayregen.record_synthetic_probe(&summary);
                format!("RayRegen smoke: {}", summary.summary_line())
            }
            Err(error) => format!("RayRegen smoke: FAIL {error}"),
        }
    }

    /// `dx12RtDenoiseDispatch`: one live frame on the caller's visibility/output textures.
    fn rt_denoise_dispatch(
        &mut self,
        ctx: u64,
        visibility: u64,
        output: u64,
        camera: &[f32],
        width: i32,
        height: i32,
    ) -> bool {
        self.rt_denoise_dispatch_common(ctx, visibility, None, None, output, camera, width, height)
    }

    /// `dx12RtDenoiseRadianceDispatch`: same chain, but the signal is the RTGI radiance pair.
    #[allow(clippy::too_many_arguments)]
    fn rt_denoise_radiance_dispatch(
        &mut self,
        ctx: u64,
        visibility: u64,
        radiance: u64,
        reference: u64,
        output: u64,
        camera: &[f32],
        width: i32,
        height: i32,
    ) -> bool {
        self.rt_denoise_dispatch_common(
            ctx,
            visibility,
            Some(radiance),
            Some(reference),
            output,
            camera,
            width,
            height,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn rt_denoise_dispatch_common(
        &mut self,
        ctx: u64,
        visibility: u64,
        radiance: Option<u64>,
        reference: Option<u64>,
        output: u64,
        camera: &[f32],
        width: i32,
        height: i32,
    ) -> bool {
        if width <= 0 || height <= 0 {
            note_rayregen_failure(
                &mut self.rayregen_failures,
                &mut self.rayregen_last_failure,
                "zero render size",
            );
            return false;
        }
        let (width, height) = (width as u32, height as u32);
        let block = match redstone_rt::gbuffer::CameraBlock::parse(camera) {
            Ok(block) => block,
            Err(error) => {
                note_rayregen_failure(
                    &mut self.rayregen_failures,
                    &mut self.rayregen_last_failure,
                    &error.to_string(),
                );
                return false;
            }
        };
        let camera = redstone_ffx::rayregen::RtDenoiseCamera::new(
            block.view,
            block.projection,
            block.position,
            block.light_direction,
        )
        .with_history(block.view_proj, block.inv_view_proj, block.prev_view_proj);
        self.last_denoise_camera = Some(camera);
        let Bridge {
            session,
            objects,
            encoders,
            rayregen,
            rayregen_failures,
            rayregen_last_failure,
            ..
        } = self;
        let Some(session) = session.as_mut() else {
            note_rayregen_failure(
                rayregen_failures,
                rayregen_last_failure,
                "no D3D12 device session",
            );
            return false;
        };
        // Port of the C++ motion policy's RR stage: reset single-signal Ray Regeneration history
        // when per-frame motion leaves the stable band instead of accumulating ghost trails.
        let motion_reset = session.capture.take_motion_reset(MotionStage::RayRegen);
        let Ok(encoder) = encoders.get_mut(ctx) else {
            note_rayregen_failure(
                rayregen_failures,
                rayregen_last_failure,
                "unknown command encoder",
            );
            return false;
        };
        if !encoder.context.is_open() {
            note_rayregen_failure(
                rayregen_failures,
                rayregen_last_failure,
                "command list is not open",
            );
            return false;
        }
        let resolve_texture = |handle: u64, what: &'static str| {
            texture_from_view_or_texture(objects, handle)
                .and_then(|handle| texture_object(objects, handle, what))
        };
        let visibility = match resolve_texture(visibility, "dx12RtDenoiseDispatch visibility") {
            Ok(texture) => texture,
            Err(error) => {
                note_rayregen_failure(rayregen_failures, rayregen_last_failure, &error.to_string());
                return false;
            }
        };
        let output = match resolve_texture(output, "dx12RtDenoiseDispatch output") {
            Ok(texture) => texture,
            Err(error) => {
                note_rayregen_failure(rayregen_failures, rayregen_last_failure, &error.to_string());
                return false;
            }
        };
        let radiance = match radiance {
            Some(handle) => match resolve_texture(handle, "dx12RtDenoiseRadianceDispatch radiance")
            {
                Ok(texture) => Some(texture),
                Err(error) => {
                    note_rayregen_failure(
                        rayregen_failures,
                        rayregen_last_failure,
                        &error.to_string(),
                    );
                    return false;
                }
            },
            None => None,
        };
        let reference = match reference {
            Some(handle) => {
                match resolve_texture(handle, "dx12RtDenoiseRadianceDispatch reference") {
                    Ok(texture) => Some(texture),
                    Err(error) => {
                        note_rayregen_failure(
                            rayregen_failures,
                            rayregen_last_failure,
                            &error.to_string(),
                        );
                        return false;
                    }
                }
            }
            None => None,
        };
        // The shared G-buffer is used only when it is READY (it built a frame) and its guides
        // match the render size; the frozen host's stale-guide rule.
        let gbuffer_guides = session
            .gbuffer
            .ready()
            .then(|| session.gbuffer.guide_slot())
            .flatten()
            .filter(|slot| {
                slot.normals.width() == width
                    && slot.normals.height() == height
                    && slot.linear_depth.width() == width
                    && slot.motion.width() == width
            })
            .map(|slot| redstone_ffx::rayregen::GbufferGuides {
                normals: &slot.normals,
                diffuse_albedo: &slot.diffuse_albedo,
                specular_albedo: &slot.specular_albedo,
                linear_depth: &slot.linear_depth,
                motion: &slot.motion,
            });
        let capture = session.capture.captured_any(session.capture.frame_id());
        let (raw_depth, raw_motion) = capture
            .as_ref()
            .map_or((None, None), |view| (Some(view.depth), Some(view.mv)));
        // The frame's subpixel projection jitter (the FSR4 capture's jitterPx/Py). The frozen
        // host hands the same quantity to `ffxDispatchDescDenoiser.jitterOffsets`; a constant
        // (0,0) misstates the projection the denoiser reprojects its history with every frame.
        let jitter = capture
            .as_ref()
            .map_or((0.0, 0.0), |view| view.frame.camera.jitter);
        self.last_denoise_jitter = jitter;
        let frame_phase = session.gbuffer.frames() as u32;
        encoder.gpu_pass_begin(&mut session.gpu_timing, &session.device, GpuPass::RtDenoise);
        let mut inputs = redstone_ffx::rayregen::LiveDispatchInputs {
            context: &mut encoder.context,
            visibility,
            raw_depth,
            raw_motion,
            gbuffer: gbuffer_guides,
            radiance,
            reference,
            output,
            render_size: (width, height),
            camera,
            jitter,
            frame_phase,
            reset: motion_reset,
        };
        let denoised = rayregen.dispatch_live(&session.device, &mut inputs);
        encoder.gpu_pass_end(&mut session.gpu_timing, GpuPass::RtDenoise);
        match denoised {
            Ok(_) => {
                *rayregen_last_failure = None;
                true
            }
            Err(redstone_ffx::FfxError::ContextRecreateRequired { .. }) => {
                // A route switch changed the denoiser's signal set. The frozen host waits for
                // the GPU, destroys and recreates its context under that wait and retries inside
                // the same frame; the JNI path falls back to the raw composite for this one
                // frame and the next frame creates the right context.
                if let Err(error) = session.device.wait_idle(Some(DEFAULT_WAIT_TIMEOUT)) {
                    note_rayregen_failure(
                        rayregen_failures,
                        rayregen_last_failure,
                        &format!("device idle before RR context recreate: {error}"),
                    );
                    return false;
                }
                rayregen.shutdown();
                note_rayregen_failure(
                    rayregen_failures,
                    rayregen_last_failure,
                    "route switch: waiting for the next frame to create the new signal set",
                );
                false
            }
            Err(error) => {
                note_rayregen_failure(rayregen_failures, rayregen_last_failure, &error.to_string());
                false
            }
        }
    }

    /// `dx12RtDenoiseRadianceStats`: blocking readback of the last direct-diffuse radiance ring.
    fn rt_denoise_radiance_stats(&mut self) -> String {
        let Some(session) = self.session.as_ref() else {
            return "rt-radiance: no device session".to_owned();
        };
        match self.rayregen.readback_radiance_stats(&session.device) {
            Ok(stats) => {
                let line = stats.summary_line();
                evidence(format!("[rt-denoise] radiance stats: {line}"));
                line
            }
            Err(error) => format!("rt-radiance: {error}"),
        }
    }

    // -- Radiance Caching (W5) ---------------------------------------------

    /// `dx12NrcConfigure`: clamp the 22-value Java push and log a change.
    ///
    /// No device is needed: Java pushes the config when the NRC stage activates, which can precede
    /// the first frame's device work. Returns whether anything changed.
    fn nrc_set_config(&mut self, config: NrcConfig) -> bool {
        self.radiance_cache.set_config(config)
    }

    /// `dx12NrcPrewarm`: start the worker context create (the first one costs ~20 s of driver
    /// shader compile). Returns "started", never "ready".
    fn nrc_prewarm(&mut self, width: i32, height: i32) -> bool {
        let render = (
            u32::try_from(width).unwrap_or(0),
            u32::try_from(height).unwrap_or(0),
        );
        let Some(session) = self.session.as_ref() else {
            if !self.radiance_cache_no_device_logged {
                self.radiance_cache_no_device_logged = true;
                evidence(
                    "[dx12-nrc-gi] dx12NrcPrewarm called before dx12CreateDevice: no context \
                     worker started",
                );
            }
            return false;
        };
        self.radiance_cache
            .prewarm(session.device.raw_device(), render)
    }

    /// `dx12NrcEnsure`: allocate the five provider buffers and bind the 44/12/4 contract.
    ///
    /// `false` while the worker context is still compiling; a typed failure is logged once and also
    /// returns `false` (Java retries and eventually latches the stage off). It never claims the
    /// deferred A–D frame path is ready.
    fn nrc_ensure(&mut self, width: i32, height: i32) -> bool {
        let render = (
            u32::try_from(width).unwrap_or(0),
            u32::try_from(height).unwrap_or(0),
        );
        let Some(session) = self.session.as_ref() else {
            if !self.radiance_cache_no_device_logged {
                self.radiance_cache_no_device_logged = true;
                evidence(
                    "[dx12-nrc-gi] dx12NrcEnsure called before dx12CreateDevice: no buffers \
                     allocated",
                );
            }
            return false;
        };
        match self
            .radiance_cache
            .ensure(session.device.raw_device(), render)
        {
            Ok(ready) => {
                if ready {
                    // Provider + contract ready, and the live A-D frame path can now record.
                    if !self.radiance_cache_frame_logged {
                        self.radiance_cache_frame_logged = true;
                        evidence(
                            "[dx12-nrc-gi] provider/context/contract ready and the live A-D frame \
                             path is available; dx12NrcFrame records clear/emit/trace/provider/\
                             metric/copy/calib/modulate on the game command list",
                        );
                    }
                }
                ready
            }
            Err(error) => {
                let message = error.to_string();
                if self.radiance_cache_ensure_error.as_deref() != Some(message.as_str()) {
                    evidence(format!("[dx12-nrc-gi] ensure failed: {message}"));
                    self.radiance_cache_ensure_error = Some(message);
                }
                false
            }
        }
    }

    /// `dx12NrcStatus`: poll a finished worker create, then report one honest line.
    fn nrc_status(&mut self) -> String {
        self.radiance_cache.poll();
        self.radiance_cache.poll_diag();
        self.radiance_cache.status_text()
    }

    /// `dx12NrcShutdown`: release the context after the GPU drains.
    fn nrc_shutdown(&mut self) {
        if let Some(session) = self.session.as_ref() {
            // ffxDestroyContext must not run while the provider still has GPU work in flight.
            let _ = session.device.wait_idle(Some(Duration::from_secs(30)));
        }
        self.radiance_cache.shutdown();
        self.radiance_cache_frame_logged = false;
        self.path_trace_indirect = None;
        self.path_trace_bridge_logged = false;
        self.radiance_cache_ensure_error = None;
    }

    /// `dx12NrcFrame`: record stages A–D plus the provider inference/training on the game list.
    ///
    /// The caller owns the four textures and the TLAS; this resolves the Java handles, builds the
    /// camera contract, and records into the open command context. It never blocks on the context
    /// worker (Java calls this only after `dx12NrcEnsure` returned true) and never waits on the
    /// diagnostic readback.
    #[allow(clippy::too_many_arguments)]
    fn nrc_frame(
        &mut self,
        ctx: u64,
        depth_view: u64,
        prediction: u64,
        composite: u64,
        scene_color: u64,
        camera: &[f32],
        width: i32,
        height: i32,
    ) -> bool {
        if width <= 0 || height <= 0 {
            return self.note_nrc_frame_failure("zero render size");
        }
        let block = match redstone_rt::gbuffer::CameraBlock::parse(camera) {
            Ok(block) => block,
            Err(error) => return self.note_nrc_frame_failure(&error.to_string()),
        };
        let camera = redstone_ffx::radiance_cache::NrcLiveCamera {
            inv_view_proj: block.inv_view_proj,
            position: block.position,
            // The shared block's light direction points away from the sun; NRC's SunDir points
            // toward it (`nrc_gi.cpp:1742-1747` negates the same slot).
            sun_direction: [
                -block.light_direction[0],
                -block.light_direction[1],
                -block.light_direction[2],
            ],
        };
        let Bridge {
            session,
            objects,
            encoders,
            radiance_cache,
            radiance_cache_ensure_error,
            path_trace_indirect,
            path_trace_bridge_logged,
            ..
        } = self;
        // Consume the path-trace hand-off: it is valid for exactly this NRC frame.
        let path_trace_source = path_trace_indirect.take();
        let Some(session) = session.as_mut() else {
            return note_nrc_frame_failure(radiance_cache_ensure_error, "no D3D12 device session");
        };
        let Some(tlas) = session.rt.active_tlas() else {
            return note_nrc_frame_failure(
                radiance_cache_ensure_error,
                "no TLAS yet (no chunk geometry built)",
            );
        };
        let tlas_gpu_va = tlas.gpu_virtual_address();
        let scene_bounds = session
            .rt
            .bounds()
            .map(|bounds| (bounds.lower, bounds.upper));
        let Ok(encoder) = encoders.get_mut(ctx) else {
            return note_nrc_frame_failure(radiance_cache_ensure_error, "unknown command encoder");
        };
        if !encoder.context.is_open() {
            return note_nrc_frame_failure(radiance_cache_ensure_error, "command list is not open");
        }
        let resolve = |handle: u64, what: &'static str| {
            texture_from_view_or_texture(objects, handle)
                .and_then(|handle| texture_object(objects, handle, what))
        };
        let depth = match resolve(depth_view, "dx12NrcFrame depth") {
            Ok(texture) => texture,
            Err(error) => {
                return note_nrc_frame_failure(radiance_cache_ensure_error, &error.to_string());
            }
        };
        let prediction = match resolve(prediction, "dx12NrcFrame prediction") {
            Ok(texture) => texture,
            Err(error) => {
                return note_nrc_frame_failure(radiance_cache_ensure_error, &error.to_string());
            }
        };
        let composite = match resolve(composite, "dx12NrcFrame composite") {
            Ok(texture) => texture,
            Err(error) => {
                return note_nrc_frame_failure(radiance_cache_ensure_error, &error.to_string());
            }
        };
        let scene_color = match resolve(scene_color, "dx12NrcFrame sceneColor") {
            Ok(texture) => texture,
            Err(error) => {
                return note_nrc_frame_failure(radiance_cache_ensure_error, &error.to_string());
            }
        };
        // Path-trace bridge (F-013-A): when this frame follows a successful path-trace dispatch,
        // hand the path-traced indirect-diffuse target to NRC as its training target and
        // correction source. Resolution is best-effort: a stale/destroyed target or a size
        // mismatch disables the bridge for this frame (hybrid/existing targets are not used,
        // because NrcGiModulate's bridge branch is only active when the input is present).
        let mut path_indirect = path_trace_source.and_then(|source| {
            if source.width != width as u32 || source.height != height as u32 {
                evidence(format!(
                    "[dx12-nrc-gi] path-trace bridge skipped: signal is {}x{}, NRC frame is \
                     {width}x{height}",
                    source.width, source.height
                ));
                return None;
            }
            match texture_object(objects, source.handle, "dx12NrcFrame pathIndirect") {
                Ok(texture) => Some(texture),
                Err(error) => {
                    evidence(format!(
                        "[dx12-nrc-gi] path-trace bridge skipped: indirect target unavailable \
                         ({error})"
                    ));
                    None
                }
            }
        });
        // NRC path-primary guides (F-013-A): the same path-trace dispatch that armed the indirect
        // signal wrote the pipeline-owned RGBA16F guide pair (u4 normal+a, u5 albedo+roughness).
        // Hand both to the bridge NRC frame only when the indirect signal is present and the pair
        // matches this frame's render size; otherwise the frame falls back to the unchanged
        // hybrid NRC route (no path target is passed, so path targets never mix with raster-only
        // inputs). The pipeline is the same Session pipeline the dispatch used.
        let path_guides = if path_indirect.is_some() {
            let guides = session
                .rt_path_trace
                .as_ref()
                .and_then(|pipeline| pipeline.path_guides())
                .filter(|(normal, albedo)| {
                    normal.width() == width as u32
                        && normal.height() == height as u32
                        && albedo.width() == width as u32
                        && albedo.height() == height as u32
                });
            match guides {
                Some((normal, albedo)) => {
                    Some(redstone_ffx::radiance_cache::NrcPathGuides { normal, albedo })
                }
                None => {
                    evidence(
                        "[dx12-nrc-gi] path-trace bridge skipped: path-primary guide textures \
                         unavailable for this render size; keeping the hybrid NRC route",
                    );
                    path_indirect = None;
                    None
                }
            }
        } else {
            None
        };
        if path_indirect.is_some() {
            if !*path_trace_bridge_logged {
                *path_trace_bridge_logged = true;
                evidence(
                    "[dx12-nrc-gi] path-trace bridge armed: NRC receives the path-traced indirect \
                     diffuse signal (training targets + additive correction)",
                );
            }
        }
        // The shared motion pulse for the NRC stage (`ngxDlssMotionTakeReset(NGX_MOTION_STAGE_NRC)`).
        // The capture computed the metric from the exact matrices the MV shader used this frame;
        // NRC only acts on the pulse together with a real camera translation (the frozen
        // `motion && cameraDelta > 4` predicate), so a fast look-around cannot reset the cache.
        let motion_reset = session.capture.take_motion_reset(MotionStage::Nrc);
        encoder.gpu_pass_begin(&mut session.gpu_timing, &session.device, GpuPass::NrcUpdate);
        let mut inputs = redstone_ffx::radiance_cache::NrcFrameInputs {
            context: &mut encoder.context,
            depth,
            prediction,
            composite,
            scene_color,
            path_indirect,
            path_guides,
            tlas_gpu_va,
            scene_bounds,
            motion_reset,
            camera,
            render_size: (width as u32, height as u32),
        };
        let recorded = radiance_cache.record_frame(&session.device, &mut inputs);
        encoder.gpu_pass_end(&mut session.gpu_timing, GpuPass::NrcUpdate);
        match recorded {
            Ok(_stats) => {
                *radiance_cache_ensure_error = None;
                true
            }
            Err(error) => note_nrc_frame_failure(radiance_cache_ensure_error, &error.to_string()),
        }
    }

    /// Log one distinct `dx12NrcFrame` failure and return `false` (the Java side latches NRC off).
    fn note_nrc_frame_failure(&mut self, what: &str) -> bool {
        note_nrc_frame_failure(&mut self.radiance_cache_ensure_error, what)
    }

    /// `dx12NrcDiag`: a non-blocking 33-float diagnostic array, or `None` before the first readback.
    fn nrc_diag(&mut self) -> Option<[f32; 33]> {
        self.radiance_cache.poll_diag().map(|diag| diag.array())
    }

    /// `dx12NrcIndirectGain`: the config gain (the Stage-D2 terms already bake it in).
    fn nrc_indirect_gain(&self) -> f32 {
        self.radiance_cache.indirect_gain()
    }

    /// `dx12Fsr4Present`: the present-path fallback for a frame without `dx12BlitSurface`.
    ///
    /// Java 26.4 skips this hook when the blit path already owns FSR4, so it normally returns
    /// `false` with the oracle's "already upscaled by blit path this process" latch. A frame that
    /// never blit (the rare present-only path) acquires the back buffer and runs the same
    /// capture → FSR4 → output-copy sequence as the blit path.
    #[allow(clippy::too_many_arguments)]
    fn fsr4_present(
        &mut self,
        ctx: u64,
        surface: u64,
        color: u64,
        depth: u64,
        motion_vectors: u64,
        render_width: i32,
        render_height: i32,
    ) -> bool {
        if self.fsr4_path.blit_successes > 0 {
            if !self.fsr4_path.present_deferred_logged {
                self.fsr4_path.present_deferred_logged = true;
                evidence(
                    "[dx12-fsr] present-path skipped: already upscaled by blit path this process",
                );
            }
            return false;
        }
        if !self.fsr4.is_active() {
            if !self.fsr4_path.present_deferred_logged {
                self.fsr4_path.present_deferred_logged = true;
                evidence("[dx12-fsr] present-path skipped: FSR4 is not active");
            }
            return false;
        }
        let Bridge {
            session,
            encoders,
            objects,
            surfaces,
            fsr4,
            fsr4_path,
            fsr4_present_inputs,
            ..
        } = self;
        let Some(session) = session.as_mut() else {
            return false;
        };
        let Ok(encoder) = encoders.get_mut(ctx) else {
            return false;
        };
        if !encoder.context.is_open() {
            return false;
        }
        let Ok(color) = objects.get(color).and_then(|object| match object {
            Object::Texture(texture) => Ok(texture),
            other => Err(BridgeError::WrongKind {
                handle: color,
                expected: "texture",
                actual: other.kind(),
            }),
        }) else {
            return false;
        };
        let Ok(surface_ref) = surfaces.get_mut(surface) else {
            return false;
        };
        if surface_ref.acquired_index().is_none() {
            if let Err(error) = surface_ref.acquire(&session.device, Some(DEFAULT_WAIT_TIMEOUT)) {
                fsr4_skip(fsr4_path, format!("present-path acquire failed: {error}"));
                return false;
            }
            evidence("[dx12-fsr] present-path: lazy acquire (no blit this frame)");
        }
        let Some(index) = surface_ref.acquired_index() else {
            return false;
        };
        let Some(back_buffer) = surface_ref.back_buffer(index) else {
            return false;
        };
        let Some(rtv) = surface_ref.rtv_handle(index) else {
            return false;
        };
        let (surface_width, surface_height, surface_format) = (
            surface_ref.width(),
            surface_ref.height(),
            surface_ref.format().dxgi(),
        );
        let (hdr, paper_white_nits) = (
            surface_ref.is_hdr(),
            surface_ref.hdr_config().paper_white_nits,
        );
        let depth_hint = if depth != 0 {
            objects.get(depth).ok().and_then(|object| match object {
                Object::Texture(texture) => Some(texture),
                _ => None,
            })
        } else if fsr4_present_inputs.depth != 0 {
            objects
                .get(fsr4_present_inputs.depth)
                .ok()
                .and_then(|object| match object {
                    Object::Texture(texture) => Some(texture),
                    _ => None,
                })
        } else {
            None
        };
        let dispatched = fsr4_blit_path(
            session,
            fsr4,
            fsr4_path,
            encoder,
            objects,
            color,
            surface_width,
            surface_height,
            surface_format,
            back_buffer,
            rtv,
            depth_hint,
            hdr,
            paper_white_nits,
            false,
            true,
        );
        if dispatched {
            fsr4_path.present_path_used = true;
            evidence(format!(
                "[dx12-fsr] present-path dispatch ok #{}: render={}x{} out={}x{} depth_hint={} \
                 backbuffer={index}",
                fsr4_path.present_successes,
                render_width.max(0),
                render_height.max(0),
                surface_width,
                surface_height,
                if depth_hint.is_some() {
                    "REAL"
                } else {
                    "SYNTHETIC"
                }
            ));
        }
        let _ = motion_vectors;
        dispatched
    }

    /// `dx12SetUpscaleParams`: store the Java upscale push (`0 = bilinear`, `1 = CAS`).
    ///
    /// CAS is applied by [`crate::blit`] on the **non-upscaler** sampled present path only, when
    /// `mode == 1 && sharpness > 0` — exactly the oracle's `sharpen` predicate
    /// (`dx12_surface.cpp:1559-1566`). An FSR4 output is already display-resolution and is never
    /// sharpened again by CAS (the oracle skips CAS for every SR output too, `:1563`); instead
    /// the same normalized sharpness is mirrored into the FSR4 runtime, where it becomes the
    /// `ffxDispatchDescUpscale` `enableSharpening`/`sharpness` fields for the next FSR4 dispatch
    /// (the SDK 4.1.2 sharpening contract: 0..1, enable at > 0). FFX 4.1.2 has no `ffxConfigure`
    /// sharpening key, so no context recreate is involved. The push is logged only when the values
    /// change so a video-settings drag does not flood the sink.
    fn set_upscale_params(&mut self, mode: i32, sharpness: f32) {
        let next = UpscaleParams {
            mode,
            sharpness: sharpness.clamp(0.0, 1.0),
        };
        // Keep the FSR4 runtime in sync even if the CAS-side value is unchanged; the two
        // runtimes start at the same neutral default, so this is normally a no-op when equal.
        self.fsr4.set_sharpness(next.sharpness);
        if next != self.upscale_params {
            evidence(format!(
                "[dx12-blit] upscale params: mode={} ({}) sharpness={:.2} (CAS applies to the \
                 sampled world present when mode=1 && sharpness>0; FSR4 output bypasses CAS and \
                 uses the same sharpness in its upscale dispatch)",
                next.mode,
                if next.mode == 1 { "CAS" } else { "bilinear" },
                next.sharpness
            ));
            self.upscale_params = next;
        }
    }

    // -- HDR10 presentation (W5.8) ----------------------------------------

    /// `dx12SetHdrConfig`: store Java's HDR10 push and apply it to every live surface.
    ///
    /// Mirrors `hdrSetConfig` (`dx12_hdr.cpp:179-200`): the environment override wins at push
    /// time, the paper white is clamped to `80..=2000`, the decision cache is invalidated, and one
    /// `[dx12-hdr] config:` line is emitted. The swapchain format is fixed at creation, so
    /// applying the config here only makes the **next** `configure`/resize take the decision; it
    /// never recreates a swapchain under an acquired frame.
    fn set_hdr_config(&mut self, mode: i32, paper_white_nits: i32) {
        let config = HdrConfig::from_env(mode, paper_white_nits);
        config.log();
        self.hdr_config = Some(config);
        for surface in self.surfaces.values_mut() {
            surface.set_hdr_config(config);
        }
    }

    /// `dx12GetHdrStatus`: the oracle's one-line status, always non-empty.
    ///
    /// The display probe runs here (not at config time) because the push happens before the
    /// window exists; a Java status request is user-triggered, so one `IDXGIOutput6` query is
    /// acceptable. The line reports the **effective** surface format (`hdr=0/1`) next to the
    /// configured mode, so "hdr=1 but Windows HDR is off" cannot be misread as active HDR10.
    fn hdr_status_text(&self) -> String {
        let config = self
            .hdr_config
            .unwrap_or_else(|| HdrConfig::from_env(0, 203));
        let surface = self
            .active_surface
            .and_then(|handle| self.surfaces.get(handle).ok())
            .or_else(|| self.surfaces.values().next());
        match surface {
            Some(surface) => {
                let format = surface.format();
                let detection =
                    redstone_gpu::detect_output(surface.hwnd()).map_err(|error| error.to_string());
                hdr_status_line(&config, Some((format, detection)))
            }
            None => hdr_status_line(&config, None),
        }
    }

    // -- Frame Generation (W5.3) ------------------------------------------

    /// `dx12SetAmdFgConfig`: the config latch + provider probe (`amd_fg.cpp:1346-1356`).
    ///
    /// Java pushes this before the surface exists. The provider is probed here only if a device
    /// already exists; otherwise the probe happens on the first status query after
    /// `dx12CreateDevice`. No FG context is created: the oracle creates the swapchain first.
    fn amd_fg_set_config(&mut self, enabled: bool) {
        if !enabled && self.fg_surface.is_some() {
            // The live surface is presenting through the FI swapchain; its lifetime belongs to the
            // surface. Disable generation now, tear the pair down on the next reconfigure.
            self.framegen.set_config_while_attached(false);
            evidence(
                "[dx12-fg] amd_fg=0 with a live FI swapchain: generation disabled; the swapchain \
                 is released on the next surface configure (restart-level toggle)",
            );
            return;
        }
        self.framegen.set_config(enabled);
        if self.framegen.effective_enabled() {
            match self.session.as_ref() {
                Some(session) => {
                    self.framegen.probe(session.device.raw_device());
                }
                None => {
                    evidence(
                        "[dx12-fg] amd_fg=1 pushed before the D3D12 device; the provider probe is \
                         deferred to the first status query after dx12CreateDevice",
                    );
                }
            }
        }
    }

    /// `dx12SetAmdFgInterpGatePx`: clamp 0..=512; the env override is applied at use.
    fn amd_fg_set_interp_gate_px(&mut self, px: i32) {
        self.framegen.set_interp_gate_px(px as f32);
    }

    /// `dx12SetFrameGenParams`: the legacy CPU interpolator is not ported (manifest-core C14);
    /// record the push and say so once.
    fn amd_fg_set_legacy_params(&mut self, mode: i32, weight: f32) {
        self.framegen.set_legacy_frame_gen_params(mode, weight);
    }

    /// `dx12AmdFgIsActive`: true only with a live FI swapchain **and** FG context.
    fn amd_fg_is_active(&self) -> bool {
        self.framegen.is_active()
    }

    /// `dx12AmdFgReset`: next prepare resets the FG history.
    fn amd_fg_reset(&mut self) {
        self.framegen.reset();
    }

    /// `dx12GetAmdFgStatus`: the oracle's `amdFgStatusText() + " | " + amdFgStatsLine()`.
    ///
    /// With `amd_fg` enabled and a device present this loads the signed DLL once and logs the
    /// provider/effect versions, which is the JNI-level "provider/status" evidence.
    fn amd_fg_status(&mut self) -> String {
        if self.framegen.effective_enabled() {
            if let Some(session) = self.session.as_ref() {
                self.framegen.probe(session.device.raw_device());
            }
        }
        format!(
            "{} | {}",
            self.framegen.status_text(),
            self.amd_fg_stats_line()
        )
    }

    /// The FG counters plus the present-callback HUD counters, one line.
    fn amd_fg_stats_line(&self) -> String {
        let fg = self.framegen.stats_line();
        let hud = match self
            .session
            .as_ref()
            .and_then(|session| session.fg_hud.as_ref())
        {
            Some(state) => {
                let stats = state.stats();
                let route = if stats.armed && !stats.failed {
                    "callback"
                } else {
                    "blit"
                };
                format!(
                    "hudRoute={route} hudCbPresents={} hudCbCopies={} hudCbDraws={} \
                     hudShadowCopies={} hudFailures={} hudMismatch={:.2}% hudArmed={} hudFailed={}",
                    stats.presents,
                    stats.copies,
                    stats.draws,
                    stats.shadow_copies,
                    stats.failures,
                    stats.mismatch_ppm as f64 / 10_000.0,
                    u8::from(stats.armed),
                    u8::from(stats.failed),
                )
            }
            None => "hudRoute=blit hudCbPresents=0 hudCbCopies=0 hudCbDraws=0 hudShadowCopies=0 \
                     hudFailures=0 hudMismatch=n/a"
                .to_owned(),
        };
        if fg.is_empty() {
            format!("stats: {hud}")
        } else {
            format!("{fg} {hud}")
        }
    }

    /// Log the combined stats line at most once every ~5 s (`amdFgLogStatsIfDue`).
    fn amd_fg_log_stats_if_due(&mut self) {
        if !self.framegen.effective_enabled() {
            return;
        }
        let now = std::time::Instant::now();
        let due = self
            .fg_stats_last
            .is_none_or(|last| now.duration_since(last) >= std::time::Duration::from_secs(5));
        if !due {
            return;
        }
        self.fg_stats_last = Some(now);
        let line = self.amd_fg_stats_line();
        evidence(format!("[dx12-fg] {line}"));
    }

    // -- shared frame capture (W5.2 JNI aliases) ---------------------------

    /// `dx12DlssBeginFrame`: bump the capture frame id and clear this frame's validity.
    fn dlss_begin_frame(&mut self, active: bool, not_rendering_game_frames: bool) {
        // Log outside the session check: this is the only way to distinguish "Java never
        // called the JNI" from "the session was not created yet" in an in-game trace.
        if self.capture_begin_logged != Some(active) {
            self.capture_begin_logged = Some(active);
            evidence(format!(
                "[dx12-capture] JNI begin active={active} session={} \
                 notRendering={not_rendering_game_frames}",
                self.session.is_some()
            ));
        }
        if let Some(session) = self.session.as_mut() {
            session.capture.begin_frame(active);
        }
        if !active {
            self.fsr4.reset();
        }
        let _ = not_rendering_game_frames;
    }

    /// `dx12DlssCaptureFrame`: run the shared MV/depth compute pass on the open game list.
    fn dlss_capture_frame(&mut self, ctx: u64, surface: u64, depth: u64, data: &[f32]) -> bool {
        let Bridge {
            session,
            encoders,
            objects,
            surfaces,
            capture_logged,
            capture_call_logged,
            capture_last_error,
            ..
        } = self;
        let frame = session
            .as_ref()
            .map_or(0, |session| session.capture.frame_id());
        let Some(session) = session.as_mut() else {
            capture_note(
                capture_last_error,
                "called but no session exists (dx12CreateDevice has not run)".to_owned(),
            );
            return false;
        };
        let Ok(encoder) = encoders.get_mut(ctx) else {
            capture_note(
                capture_last_error,
                format!("called frame={frame} but ctx=0x{ctx:016X} is not a live encoder"),
            );
            return false;
        };
        let mut slot = encoder.context.current_slot();
        if !*capture_call_logged {
            *capture_call_logged = true;
            evidence(format!(
                "[dx12-capture] called frame={frame} slot={slot} ctx=0x{ctx:016X} \
                 surface=0x{surface:016X} depth=0x{depth:016X} open={}",
                encoder.context.is_open()
            ));
        }
        if !encoder.context.is_open() {
            // The Java capture runs at `renderLevel` TAIL, which can be after the W2 render pass
            // closed/submitted the shared list. Opening it here records the capture into the list
            // the following blit will reuse (`begin` is idempotent on the Java side).
            if let Err(error) = encoder.context.begin(&session.device) {
                capture_note(
                    capture_last_error,
                    format!(
                        "called frame={frame} slot={slot} but the shared encoder/list is closed \
                         and reopening it failed: {error}"
                    ),
                );
                return false;
            }
            capture_note(
                capture_last_error,
                "opened the closed shared list for capture \
                 (renderLevel TAIL ran after the render pass closed)"
                    .to_owned(),
            );
            slot = encoder.context.current_slot();
        }
        let Some(depth) = objects.get(depth).ok().and_then(|object| match object {
            Object::Texture(texture) => Some(texture),
            _ => None,
        }) else {
            capture_note(
                capture_last_error,
                format!(
                    "called frame={frame} slot={slot} but depth=0x{depth:016X} is not a live \
                     texture (view or stale handle)"
                ),
            );
            return false;
        };
        let Some(surface) = surfaces.get(surface).ok() else {
            capture_note(
                capture_last_error,
                format!(
                    "called frame={frame} slot={slot} but surface=0x{surface:016X} is not live"
                ),
            );
            return false;
        };
        let out = (surface.width(), surface.height());
        if out.0 == 0 || out.1 == 0 {
            capture_note(
                capture_last_error,
                format!(
                    "called frame={frame} slot={slot} but the surface is {}x{}",
                    out.0, out.1
                ),
            );
            return false;
        }
        let device = &session.device;
        // The capture hook runs at `renderLevel` TAIL, before the vanilla world pass ends, so the
        // depth is still a `DEPTH_WRITE` attachment here. Transition it through **this encoder's**
        // state tracker (the frontend pass and the shared capture encoder are the same
        // `Dx12Device.sharedEncoder`), which records `Before = DEPTH_WRITE`; the old hard-coded
        // `COMMON` raw barrier was debug-layer ERROR 527 every frame, and its `COMMON` restore made
        // the world pass's own `DEPTH_WRITE -> COMMON` restore fail too.
        if let Err(error) = encoder
            .context
            .transition_texture(depth, ResourceUse::ShaderRead)
        {
            capture_note(
                capture_last_error,
                format!("called frame={frame} but the depth transition failed: {error}"),
            );
            return false;
        }
        let guard = redstone_gpu::cmd::ForeignDispatch::begin(&mut encoder.context);
        let Some(list) = guard.command_list() else {
            drop(guard);
            let _ = encoder
                .context
                .transition_texture(depth, ResourceUse::Common);
            capture_note(
                capture_last_error,
                format!(
                    "called frame={frame} slot={slot} but ForeignDispatch could not get an open \
                     command list"
                ),
            );
            return false;
        };
        let result = session
            .capture
            .capture(device, list, slot, depth.raw(), out, data, None);
        drop(guard);
        let restored = encoder
            .context
            .transition_texture(depth, ResourceUse::Common);
        match result {
            Ok(()) => {
                if let Err(error) = restored {
                    capture_note(
                        capture_last_error,
                        format!(
                            "capture recorded but the depth COMMON restore failed: {error} \
                             (the end-of-list restore still covers it)"
                        ),
                    );
                }
                if !*capture_logged {
                    *capture_logged = true;
                    let view = session
                        .capture
                        .captured_any(session.capture.frame_id())
                        .or_else(|| session.capture.captured(slot, session.capture.frame_id()));
                    evidence(format!(
                        "[dx12-capture] first frame ok: {} slot={slot} stored={:?} out={}x{}",
                        view.as_ref().map_or("(missing)", |view| {
                            if view.frame.synthetic_mv {
                                "depth=REAL mv=SYNTHETIC"
                            } else {
                                "depth=REAL mv=REAL"
                            }
                        }),
                        session.capture.capture_location(),
                        out.0,
                        out.1
                    ));
                }
                true
            }
            Err(error) => {
                let text = error.to_string();
                if capture_last_error.as_deref() != Some(&text) {
                    *capture_last_error = Some(text.clone());
                    evidence(format!("[dx12-capture] skipped: {text}"));
                }
                false
            }
        }
    }

    /// `dx12DlssReset`: drop capture history and the FSR temporal history.
    fn dlss_reset(&mut self) {
        if let Some(session) = self.session.as_mut() {
            session.capture.reset();
        }
        self.fsr4.reset();
        // The oracle's dx12DlssReset also resets the FG history (`jni_bridge_p5.cpp`), because a
        // scene cut invalidates both temporal filters.
        self.framegen.reset();
        // ... and the Ray Regeneration denoiser history (`rtDenoiseReset`,
        // `fsr_ray_regeneration.cpp:2454-2472`): a scene/size cut otherwise reprojects the old
        // mask into the new one for several frames.
        self.rayregen.reset();
        // The four-signal path-trace RR context is an independent runtime with its own history;
        // it must be reset on the same scene/size cuts or cuts ghost the previous world.
        self.rayregen_path_trace.reset();
    }

    // -- RT scene (W4.1) ---------------------------------------------------

    /// `dx12RtUpdateSection`: decode one packed section into the CPU registry.
    ///
    /// Returns `false` (with one WARN line) for every rejection, exactly like the oracle's
    /// `failQuiet`: this runs on a chunk-worker thread and an exception would abort the whole
    /// section-build batch (`jni_bridge_p68.cpp:21-24`).
    fn rt_update_section(&mut self, upload: SectionUpload<'_>) -> Result<bool, BridgeError> {
        let session = self.ensure_session_mut()?;
        match session.rt.update_section(upload) {
            Ok(()) => Ok(true),
            Err(error) => {
                redstone_diag::log(
                    Level::Warn,
                    format!("[dx12-native] dx12RtUpdateSection: {error}"),
                );
                Ok(false)
            }
        }
    }

    /// `dx12RtRemoveSection`: drop every layer of `node`; `false` when nothing was registered.
    fn rt_remove_section(&mut self, node: i64) -> Result<bool, BridgeError> {
        let session = self.ensure_session_mut()?;
        Ok(session.rt.remove_section(node))
    }

    /// `dx12RtClearScene`: drop the whole scene (world exit / dimension change).
    fn rt_clear_scene(&mut self) -> Result<(), BridgeError> {
        let session = self.ensure_session_mut()?;
        session.rt.reset();
        Ok(())
    }

    /// `dx12RtBuildScene`: record this frame's BLAS builds and (when dirty) the TLAS.
    ///
    /// The caller (Java) has an open list on `ctx`; the scene records through the W2 context's
    /// `ForeignDispatch` guard. A build failure logs and returns `false`: Java's driver counts a
    /// dispatch failure and skips the frame (`Dx12RtShadowDriver.java:891-895`), it does not throw.
    fn rt_build_scene(&mut self, ctx: u64) -> Result<bool, BridgeError> {
        let Bridge {
            session, encoders, ..
        } = self;
        let session = session.as_mut().ok_or(BridgeError::NotInitialized)?;
        let encoder = encoders.get_mut(ctx)?;
        let Session {
            device,
            rt,
            gpu_timing,
            ..
        } = session;
        encoder.gpu_pass_begin(gpu_timing, device, GpuPass::RtBuild);
        let built = rt.build(device, &mut encoder.context);
        encoder.gpu_pass_end(gpu_timing, GpuPass::RtBuild);
        match built {
            Ok(()) => Ok(true),
            Err(error) => {
                redstone_diag::log(
                    Level::Warn,
                    format!("[dx12-native] dx12RtBuildScene: {error}"),
                );
                Ok(false)
            }
        }
    }

    /// `dx12RtStats`: the oracle's `sections=%d built=%d tris=%d tlas=%s` line.
    fn rt_stats(&self) -> String {
        match &self.session {
            Some(session) => session.rt.stats().line(),
            None => "sections=0 built=0 tris=0 tlas=no".to_owned(),
        }
    }

    /// `dx12GpuTimingPoll`: non-blocking drain of completed opt-in GPU pass timing captures.
    ///
    /// Reaps only submissions whose fence already completed (`GetCompletedValue`), copies their
    /// resolved ticks out of the readback ring and returns the new `gpuTiming v1` lines. It never
    /// submits, waits or idles. Returns [`redstone_gpu::TIMING_DISABLED_REPORT`] when the session
    /// does not exist or `DX12_GPU_TIMING=1` was not set when it was created.
    fn gpu_timing_poll_text(&mut self) -> String {
        let Some(session) = self.session.as_mut() else {
            return redstone_gpu::TIMING_DISABLED_REPORT.to_owned();
        };
        let Session {
            device, gpu_timing, ..
        } = session;
        let Some(timers) = gpu_timing.as_mut() else {
            return redstone_gpu::TIMING_DISABLED_REPORT.to_owned();
        };
        timers.poll(device);
        timers.drain_report()
    }

    /// `dx12GpuTimingScope`: open/close one named opt-in GPU timestamp span on a Java-emitted
    /// render pass. `scope` 1 is the 26.4 main world pass (`world_raster`); selectors 2..=8 are
    /// the appended world frame-graph passes (`world_sky`, `world_clouds`, `world_water_mask`,
    /// `world_outline`, `world_see_through`, `world_always_on_top`,
    /// `world_always_on_top_depth`).
    ///
    /// Diagnostic, opt-in and deliberately infallible: a missing session, timing off, an unknown
    /// scope id, an unknown encoder or a closed command list is a silent no-op because the export
    /// is `void` and must never disturb the frame. Every `begin`/`end` goes through the same
    /// [`GpuPassTimers`] ring (and the same `ForeignDispatch` raw-list guard) as the native pass
    /// spans; no query is created when timing is off.
    fn gpu_timing_scope(&mut self, handle: u64, scope: u32, begin: bool) {
        let Some(pass) = GpuPass::from_timing_scope(scope) else {
            return;
        };
        let Bridge {
            session,
            encoders,
            objects,
            ..
        } = self;
        let Some(session) = session.as_mut() else {
            return;
        };
        let Session {
            device, gpu_timing, ..
        } = session;
        let Some(timers) = gpu_timing.as_mut() else {
            return;
        };
        let Ok(encoder) = require_encoder_mut(encoders, objects, handle) else {
            return;
        };
        let key = encoder.gpu_timing_key();
        if begin {
            timers.begin_pass(device, &mut encoder.context, key, pass);
        } else {
            timers.end_pass(&mut encoder.context, key, pass);
        }
    }

    /// `dx12RtSetSunCone`: record the wanted cone/sample count (applied by
    /// [`Bridge::rt_ensure_pipeline`]).
    fn rt_set_sun_cone(&mut self, angle_deg: f32, samples: i32) -> Result<(), BridgeError> {
        let session = self.ensure_session_mut()?;
        let next = redstone_rt::rtpso::SunConeConfig::clamped(angle_deg, samples);
        if next == session.rt_sun_cone {
            return Ok(());
        }
        session.rt_sun_cone = next;
        evidence(format!(
            "rt-shadow sun cone: rt_sun_angle={}deg rt_samples={} \
             (penumbra half-width = distance * tan(angle))",
            next.angle_text(),
            next.samples
        ));
        Ok(())
    }

    /// `dx12RtSetBuiltinMode`: the Java driver's built-in-mode latch (`true` = no shader pack).
    fn rt_set_builtin_mode(&mut self, enabled: bool) -> Result<(), BridgeError> {
        let session = self.ensure_session_mut()?;
        if session.rt_builtin_mode == enabled {
            return Ok(());
        }
        session.rt_builtin_mode = enabled;
        evidence(format!(
            "rt-shadow builtin mode: enabled={} (shader pack {})",
            if enabled { "true" } else { "false" },
            if enabled { "off" } else { "on" }
        ));
        Ok(())
    }

    /// `dx12RtEnsurePipeline`: create the mask RTPSO, or rebuild it when the wanted cone changed.
    ///
    /// A live change retires the old pipeline instead of dropping it: a `DispatchRays` from a
    /// previous frame may still reference its state object, so up to
    /// [`redstone_rt::rtpso::RETIRE_DEPTH`] stay alive (the oracle's `gRetiredPipelines`).
    fn rt_ensure_pipeline(&mut self) -> Result<bool, BridgeError> {
        let session = self.ensure_session_mut()?;
        let wanted = session.rt_sun_cone;
        if let Some(existing) = &session.rt_mask {
            if existing.config().same_shader(&wanted) {
                return Ok(true);
            }
            let previous = existing.config();
            let old = session.rt_mask.take().expect("checked above");
            let old_spp = previous.samples;
            let old_angle = previous.angle_text();
            session.rt_mask_retired.push(old);
            while session.rt_mask_retired.len() > redstone_rt::rtpso::RETIRE_DEPTH {
                session.rt_mask_retired.remove(0);
            }
            evidence(format!(
                "rt-shadow shader: sun-cone params changed (spp {old_spp}->{}, sunAngle \
                 {old_angle}->{}deg) — rebuilding RTPSO (old state object retired, {} in ring)",
                wanted.samples,
                wanted.angle_text(),
                session.rt_mask_retired.len()
            ));
        }
        let Session { device, .. } = session;
        match redstone_rt::rtpso::MaskPipeline::create(device, wanted) {
            Ok(pipeline) => {
                session.rt_mask = Some(pipeline);
                Ok(true)
            }
            Err(error) => {
                redstone_diag::log(
                    Level::Warn,
                    format!("[dx12-native] dx12RtEnsurePipeline: {error}"),
                );
                Ok(false)
            }
        }
    }

    /// `dx12RtDispatch`: record the authored sun-cone mask on the encoder's open list.
    ///
    /// `depth_view` is the Java `Dx12GpuTextureView` handle; its backing texture is the t0 source.
    /// A failure logs and returns `false` (the driver counts a skipped dispatch), never throws.
    #[allow(clippy::too_many_arguments)]
    fn rt_dispatch(
        &mut self,
        ctx: u64,
        depth_view: u64,
        out_texture: u64,
        uniform_buffer: u64,
        uniform_offset: u32,
        width: u32,
        height: u32,
    ) -> Result<bool, BridgeError> {
        let Bridge {
            session,
            encoders,
            objects,
            ..
        } = self;
        let session = session.as_mut().ok_or(BridgeError::NotInitialized)?;
        let Some(pipeline) = session.rt_mask.as_ref() else {
            redstone_diag::log(
                Level::Warn,
                "[dx12-native] dx12RtDispatch: RTPSO not ready (dx12RtEnsurePipeline has not succeeded)",
            );
            return Ok(false);
        };
        let depth_texture = match objects.get(depth_view)? {
            Object::TextureView { texture, .. } => *texture,
            Object::Texture(_) => depth_view,
            other => {
                return Err(BridgeError::WrongKind {
                    handle: depth_view,
                    expected: "texture view",
                    actual: other.kind(),
                });
            }
        };
        let depth = match objects.get(depth_texture)? {
            Object::Texture(texture) => texture,
            other => {
                return Err(BridgeError::WrongKind {
                    handle: depth_texture,
                    expected: "texture",
                    actual: other.kind(),
                });
            }
        };
        // W4.7: the G-buffer/denoiser exports have no depth argument in the Java ABI; this is the
        // same depth texture the mask is about to read, remembered so those passes can bind it.
        session.rt_depth = Some(depth_texture);
        let output = match objects.get(out_texture)? {
            Object::Texture(texture) => texture,
            other => {
                return Err(BridgeError::WrongKind {
                    handle: out_texture,
                    expected: "texture",
                    actual: other.kind(),
                });
            }
        };
        let uniforms = match objects.get(uniform_buffer)? {
            Object::Buffer(buffer) => buffer,
            other => {
                return Err(BridgeError::WrongKind {
                    handle: uniform_buffer,
                    expected: "buffer",
                    actual: other.kind(),
                });
            }
        };
        let encoder = encoders.get_mut(ctx)?;
        encoder.gpu_pass_begin(&mut session.gpu_timing, &session.device, GpuPass::RtShadow);
        let dispatched = redstone_rt::sun_mask::dispatch(
            &session.device,
            &mut encoder.context,
            pipeline,
            &session.rt,
            depth,
            output,
            uniforms,
            uniform_offset,
            width,
            height,
        );
        encoder.gpu_pass_end(&mut session.gpu_timing, GpuPass::RtShadow);
        match dispatched {
            Ok(()) => Ok(true),
            Err(error) => {
                redstone_diag::log(
                    Level::Warn,
                    format!("[dx12-native] dx12RtDispatch: {error}"),
                );
                Ok(false)
            }
        }
    }

    /// `dx12RtMaskStats`: the blocking five-band readback of a mask texture.
    ///
    /// Returns `Ok(None)` (Java logs "mask readback unavailable") for every rejection: an invalid
    /// handle, a texture of the wrong format, or a failed readback.
    ///
    /// The readback must NOT be gated on the bridge's encoder `is_open()` state. It runs through
    /// `rt::stats::read_rows`, which owns a fresh `CommandContext`/allocator/list and waits on its
    /// own queue ticket; it never waits on a caller's recording. In the shipped profile Java
    /// samples on the client tick while the previous frame's async submit still leaves the
    /// bridge encoder flagged open (P61 deferred settlement), so an open-list rejection silently
    /// emptied every mask series (the oracle readbacks regardless). See JNI-BRIDGE.md row 41.
    fn rt_mask_stats(
        &mut self,
        texture: u64,
        tag: &str,
        label: &str,
    ) -> Result<Option<String>, BridgeError> {
        let Bridge {
            session, objects, ..
        } = self;
        let Some(session) = session.as_mut() else {
            redstone_diag::log(
                Level::Warn,
                "[dx12-native] dx12RtMaskStats: no device session",
            );
            return Ok(None);
        };
        let texture = match objects.get(texture)? {
            Object::Texture(texture) => texture,
            other => {
                redstone_diag::log(
                    Level::Warn,
                    format!(
                        "[dx12-native] dx12RtMaskStats: handle is a {}, not a texture",
                        other.kind()
                    ),
                );
                return Ok(None);
            }
        };
        match redstone_rt::sun_mask::mask_stats(&session.device, texture, tag, label) {
            Ok(report) => {
                let mut summary = report.summary.clone();
                for path in &report.pgm_paths {
                    if let Some(name) = path.file_name().and_then(std::ffi::OsStr::to_str) {
                        summary.push_str(" | wrote ");
                        summary.push_str(name);
                    }
                }
                Ok(Some(summary))
            }
            Err(error) => {
                redstone_diag::log(
                    Level::Warn,
                    format!("[dx12-native] dx12RtMaskStats: {error}"),
                );
                Ok(None)
            }
        }
    }

    /// `dx12RtxLightingConfigure`: select the legacy mask (0) or RTGI radiance mode (1).
    fn rt_set_lighting_mode(&mut self, enabled: bool) -> Result<(), BridgeError> {
        let session = self.ensure_session_mut()?;
        session.rt_lighting_mode = enabled;
        redstone_rt::radiance::set_lighting_mode(enabled);
        Ok(())
    }

    /// `dx12RtDispatchRadiance`: lazily ensure the RTPSO, then record the pass.
    #[allow(clippy::too_many_arguments)]
    fn rt_dispatch_radiance(
        &mut self,
        ctx: u64,
        depth_view: u64,
        radiance_texture: u64,
        reference_texture: u64,
        uniform_buffer: u64,
        uniform_offset: u32,
        width: u32,
        height: u32,
        camera_x: f32,
        camera_y: f32,
        camera_z: f32,
    ) -> Result<bool, BridgeError> {
        let Bridge {
            session,
            encoders,
            objects,
            ..
        } = self;
        let session = session.as_mut().ok_or(BridgeError::NotInitialized)?;
        if !ensure_radiance_pipeline(session)? {
            return Ok(false);
        }
        let encoder = encoders.get_mut(ctx)?;
        let Session {
            device,
            gpu_timing,
            rt_radiance,
            rt,
            lights,
            ..
        } = session;
        let Some(pipeline) = rt_radiance.as_mut() else {
            return Ok(false);
        };
        let depth_handle = texture_from_view_or_texture(objects, depth_view)?;
        let depth = texture_object(objects, depth_handle, "dx12RtDispatchRadiance depth")?;
        let radiance =
            texture_object(objects, radiance_texture, "dx12RtDispatchRadiance radiance")?;
        let reference = texture_object(
            objects,
            reference_texture,
            "dx12RtDispatchRadiance reference",
        )?;
        let uniforms = buffer_object(objects, uniform_buffer, "dx12RtDispatchRadiance uniforms")?;
        // W4.10: upload this frame's packed light list + camera-centred candidate grid into the
        // descriptor set's buffers. An empty list leaves the zeroed buffers bound and the
        // evidence reports `lights=0`; `PassParams.w` is written by Java from `dx12RtxLightsCount`.
        let set = redstone_rt::rtpso::descriptor_set(&encoder.context);
        let payload = lights.build_grid([camera_x, camera_y, camera_z]);
        let payload = payload.as_ref().cloned().unwrap_or_default();
        if let Err(error) = pipeline.upload_lights(set, &payload) {
            redstone_diag::log(
                Level::Warn,
                format!("[dx12-native] dx12RtDispatchRadiance: light upload failed: {error}"),
            );
            return Ok(false);
        }
        encoder.gpu_pass_begin(gpu_timing, device, GpuPass::RtRadiance);
        let dispatched = redstone_rt::radiance::dispatch(
            device,
            &mut encoder.context,
            pipeline,
            rt,
            depth,
            radiance,
            reference,
            uniforms,
            uniform_offset,
            width,
            height,
        );
        encoder.gpu_pass_end(gpu_timing, GpuPass::RtRadiance);
        match dispatched {
            Ok(()) => Ok(true),
            Err(error) => {
                redstone_rt::radiance::log_skip(&error.to_string());
                redstone_diag::log(
                    Level::Warn,
                    format!("[dx12-native] dx12RtDispatchRadiance: {error}"),
                );
                Ok(false)
            }
        }
    }

    /// `dx12RtDispatchReflections`: lazily ensure the RTPSO, then record the water pass.
    #[allow(clippy::too_many_arguments)]
    fn rt_dispatch_reflections(
        &mut self,
        ctx: u64,
        depth_view: u64,
        output_texture: u64,
        scene_color_view: u64,
        uniform_buffer: u64,
        uniform_offset: u32,
        width: u32,
        height: u32,
        camera_x: f32,
        camera_y: f32,
        camera_z: f32,
    ) -> Result<bool, BridgeError> {
        let Bridge {
            session,
            encoders,
            objects,
            ..
        } = self;
        let session = session.as_mut().ok_or(BridgeError::NotInitialized)?;
        if !ensure_reflection_pipeline(session)? {
            return Ok(false);
        }
        let Some(pipeline) = session.rt_reflections.as_ref() else {
            return Ok(false);
        };
        let depth_handle = texture_from_view_or_texture(objects, depth_view)?;
        let depth = texture_object(objects, depth_handle, "dx12RtDispatchReflections depth")?;
        let output = texture_object(objects, output_texture, "dx12RtDispatchReflections output")?;
        let color_handle = texture_from_view_or_texture(objects, scene_color_view)?;
        let scene_color = texture_object(
            objects,
            color_handle,
            "dx12RtDispatchReflections scene colour",
        )?;
        let uniforms = buffer_object(
            objects,
            uniform_buffer,
            "dx12RtDispatchReflections uniforms",
        )?;
        // The camera coordinates are only used by the Java-side uniform writer.
        let _ = (camera_x, camera_y, camera_z);
        let encoder = encoders.get_mut(ctx)?;
        encoder.gpu_pass_begin(
            &mut session.gpu_timing,
            &session.device,
            GpuPass::RtReflections,
        );
        let dispatched = redstone_rt::reflections::dispatch(
            &session.device,
            &mut encoder.context,
            pipeline,
            &session.rt,
            depth,
            output,
            scene_color,
            uniforms,
            uniform_offset,
            width,
            height,
        );
        encoder.gpu_pass_end(&mut session.gpu_timing, GpuPass::RtReflections);
        match dispatched {
            Ok(()) => Ok(true),
            Err(error) => {
                redstone_rt::reflections::log_skip(&error.to_string());
                redstone_diag::log(
                    Level::Warn,
                    format!("[dx12-native] dx12RtDispatchReflections: {error}"),
                );
                Ok(false)
            }
        }
    }

    /// `dx12RtPathTraceSetEntityBoxes`: store scoped dynamic proxy AABB records (entities, dropped
    /// items, particles, block entities, held items; capped at `ENTITY_BOX_CAPACITY` = 64 boxes)
    /// for the opt-in path tracer. Java calls this only while `rt_path_trace=1`; the buffer is mirrored
    /// into the path-trace `t6` diagnostic buffer by the next `dx12RtDispatchPathTrace` and is
    /// NOT referenced by any shipped-default pass.
    ///
    /// P-021b: the sanitized boxes are also handed to the RT scene ([`AccelScene::set_entity_proxies`])
    /// where each valid box becomes a dynamic instance of the shared unit-cube BLAS in the main
    /// TLAS (one per AABB, scale+translate transform, SOLID opaque hit group, six proxy face
    /// records in the TLAS slot's hit-attribute snapshot). The scene compares the parsed geometry
    /// against its retained proxy set and arms the existing TLAS dirty flag only when something
    /// actually changed, so repeated identical uploads never rebuild; every call also acts as the
    /// path-tracer keep-alive that keeps the proxy instances alive in the main TLAS.
    fn rt_path_trace_set_entity_boxes(&mut self, boxes: Vec<f32>) -> Result<(), BridgeError> {
        let session = self.ensure_session_mut()?;
        let max_floats = redstone_rt::rtpso::ENTITY_BOX_CAPACITY as usize * 16;
        let capped = &boxes[..boxes.len().min(max_floats)];
        // Compare the sanitized incoming data against the retained Vec before touching it, so a
        // repeated upload with the same proxies neither allocates nor bumps the upload revision.
        let mut changed = session.path_trace_entity_boxes.len() != capped.len();
        if !changed {
            for (current, raw) in session.path_trace_entity_boxes.iter().zip(capped.iter()) {
                let value = if raw.is_finite() { *raw } else { 0.0 };
                if current.to_bits() != value.to_bits() {
                    changed = true;
                    break;
                }
            }
        }
        if changed {
            session.path_trace_entity_boxes.clear();
            session.path_trace_entity_boxes.extend(
                capped
                    .iter()
                    .map(|value| if value.is_finite() { *value } else { 0.0 }),
            );
            session.path_trace_entity_revision = session.path_trace_entity_revision.wrapping_add(1);
        }
        // Hand the sanitized boxes to the RT scene as dynamic TLAS proxy cubes. This runs even
        // when the content did not change: the scene records the revision, compares parsed
        // geometry (word-3-only updates are no-ops) and resets its keep-alive age.
        session.rt.set_entity_proxies(
            &session.path_trace_entity_boxes,
            session.path_trace_entity_revision,
        );
        Ok(())
    }

    /// `dx12RtPathTraceSetAtlasSrv`: remember the Java `Dx12GpuTextureView.handle()` of the
    /// stitched Minecraft block atlas for the opt-in path tracer (0 = unavailable/unbound).
    ///
    /// The handle is not a raw SRV pointer: it is the native `Object::TextureView` registry
    /// handle returned by `Dx12GpuTextureView.handle()`. At dispatch time the bridge resolves it
    /// to that view's persistent SRV and copies the descriptor from the view heap's CPU mirror
    /// into the path-trace set. The Java adapter re-resolves the atlas every frame (and passes 0
    /// while the atlas is still loading or after an atlas reload closes the view), so a stale
    /// handle can never latch: resolution failure just keeps the block-average fallback.
    fn rt_path_trace_set_atlas_srv(&mut self, view_handle: u64) -> Result<(), BridgeError> {
        let session = self.ensure_session_mut()?;
        if session.path_trace_atlas_view != view_handle {
            session.path_trace_atlas_view = view_handle;
            session.path_trace_atlas_warned = false;
        }
        if view_handle == 0 {
            session.path_trace_atlas_logged = 0;
        }
        Ok(())
    }

    /// `dx12RtPathTraceSetLabPbrAtlases`: queue a rebuilt pair of LabPBR `_s`/`_n` sidecar atlases
    /// for the opt-in path tracer. Empty arrays (or width/height 0) clear the binding and keep
    /// the exact block-average material fallback. The bytes are uploaded into pipeline-owned
    /// RGBA8_UNORM textures (`t12`/`t13`) on the next path-trace dispatch, and the `_s` upload
    /// also derives the dedicated emissive atlas (`t14`: `_s` alpha replicated into RGB) so
    /// primary emission does not depend on the sampled `_s` alpha channel; unchanged generation
    /// skips the upload entirely (never a per-frame copy).
    fn rt_path_trace_set_labpbr_atlases(
        &mut self,
        width: u32,
        height: u32,
        specular: Vec<u8>,
        normal: Vec<u8>,
    ) -> Result<(), BridgeError> {
        let session = self.ensure_session_mut()?;
        let unbind = width == 0 || height == 0 || (specular.is_empty() && normal.is_empty());
        if unbind {
            session.path_trace_labpbr_specular = None;
            session.path_trace_labpbr_normal = None;
            session.path_trace_labpbr_width = 0;
            session.path_trace_labpbr_height = 0;
        } else {
            let expected = width as usize * height as usize * 4;
            for (what, bytes) in [("_s", &specular), ("_n", &normal)] {
                if !bytes.is_empty() && (bytes.len() != expected || bytes.len() > 64 * 1024 * 1024)
                {
                    return Err(BridgeError::Argument {
                        message: format!(
                            "dx12RtPathTraceSetLabPbrAtlases: {what} atlas has {} bytes, \
                             expected {expected} for {width}x{height} RGBA8 (max 64 MiB)",
                            bytes.len()
                        ),
                    });
                }
            }
            session.path_trace_labpbr_specular = (!specular.is_empty()).then_some(specular);
            session.path_trace_labpbr_normal = (!normal.is_empty()).then_some(normal);
            session.path_trace_labpbr_width = width;
            session.path_trace_labpbr_height = height;
        }
        session.path_trace_labpbr_generation = session.path_trace_labpbr_generation.wrapping_add(1);
        if session.path_trace_labpbr_generation == 0 {
            session.path_trace_labpbr_generation = 1;
        }
        session.path_trace_labpbr_warned = false;
        Ok(())
    }

    /// `dx12RtDispatchPathTrace`: record the opt-in path-tracing prototype dispatch.
    ///
    /// Stage-A wiring: four caller-owned RGBA16F signal targets, the caller's
    /// `PathTraceConstants` buffer/offset, and the existing main/water TLAS plus the existing
    /// block-light store. Since P-021b the main TLAS also carries the dynamic entity/particle
    /// proxy cube instances handed over by `dx12RtPathTraceSetEntityBoxes` (rebuilt by the next
    /// `dx12RtBuildScene` after a geometry change). The pipeline is created lazily only when Java calls this export while
    /// `rt_path_trace=1`; the default-off client never reaches it.
    #[allow(clippy::too_many_arguments)]
    fn rt_dispatch_path_trace(
        &mut self,
        ctx: u64,
        direct_diffuse_texture: u64,
        indirect_diffuse_texture: u64,
        direct_specular_texture: u64,
        indirect_specular_texture: u64,
        uniform_buffer: u64,
        uniform_offset: u32,
        width: u32,
        height: u32,
        camera_x: f32,
        camera_y: f32,
        camera_z: f32,
    ) -> Result<bool, BridgeError> {
        let Bridge {
            session,
            encoders,
            objects,
            rayregen_path_trace,
            last_denoise_camera,
            last_denoise_jitter,
            path_trace_indirect,
            ..
        } = self;
        // Any new path-trace dispatch invalidates the previous frame's bridge source; only a
        // successful dispatch below re-arms it for the NRC frame that follows.
        *path_trace_indirect = None;
        let session = session.as_mut().ok_or(BridgeError::NotInitialized)?;
        if !ensure_path_trace_pipeline(session)? {
            return Ok(false);
        }
        // Resolve the Java block-atlas view handle pushed by `dx12RtPathTraceSetAtlasSrv`.
        // A zero/closed/stale handle is simply "no atlas" and keeps the block-average fallback.
        let atlas_handle = session.path_trace_atlas_view;
        let atlas_binding = resolve_path_trace_atlas(objects, atlas_handle);
        if atlas_binding.is_none() && atlas_handle != 0 && !session.path_trace_atlas_warned {
            session.path_trace_atlas_warned = true;
            redstone_diag::log(
                Level::Warn,
                format!(
                    "[dx12-native] dx12RtDispatchPathTrace: atlas view handle \
                     0x{atlas_handle:016X} did not resolve to a texture SRV; keeping the \
                     block-average material fallback"
                ),
            );
        }
        if let Some(binding) = atlas_binding {
            if session.path_trace_atlas_logged != atlas_handle {
                session.path_trace_atlas_logged = atlas_handle;
                evidence(format!(
                    "[dx12-native] path-trace atlas SRV bound: handle=0x{atlas_handle:016X} \
                     size={}x{} format={} hardware_linear={} (copied from the view-heap CPU mirror \
                     into path-trace t11)",
                    binding.width, binding.height, binding.format.0, binding.srv.hardware_linear
                ));
            }
        }
        let atlas = atlas_binding.map(|binding| binding.srv);
        let encoder = encoders.get_mut(ctx)?;
        let Session {
            device,
            gpu_timing,
            rt_path_trace,
            rt,
            lights,
            path_trace_light_cache,
            gbuffer,
            capture,
            rt_path_trace_rr_outputs,
            path_trace_entity_boxes,
            path_trace_entity_revision,
            path_trace_labpbr_specular,
            path_trace_labpbr_normal,
            path_trace_labpbr_width,
            path_trace_labpbr_height,
            path_trace_labpbr_generation,
            path_trace_labpbr_logged_generation,
            path_trace_labpbr_warned,
            ..
        } = session;
        let Some(pipeline) = rt_path_trace.as_mut() else {
            return Ok(false);
        };
        // Same motion-adaptive history rejection as the legacy RR route (and the C++ oracle's
        // rt_motion_policy): consume the shared metric before borrowing capture guides below.
        let motion_reset = capture.take_motion_reset(MotionStage::RayRegen);
        let direct_diffuse = texture_object(
            objects,
            direct_diffuse_texture,
            "dx12RtDispatchPathTrace direct diffuse",
        )?;
        let indirect_diffuse = texture_object(
            objects,
            indirect_diffuse_texture,
            "dx12RtDispatchPathTrace indirect diffuse",
        )?;
        let direct_specular = texture_object(
            objects,
            direct_specular_texture,
            "dx12RtDispatchPathTrace direct specular",
        )?;
        let indirect_specular = texture_object(
            objects,
            indirect_specular_texture,
            "dx12RtDispatchPathTrace indirect specular",
        )?;
        let uniforms = buffer_object(objects, uniform_buffer, "dx12RtDispatchPathTrace uniforms")?;
        let set = redstone_rt::rtpso::descriptor_set(&encoder.context);
        let material_view = rt.material_view();
        if let Err(error) = pipeline.upload_material_snapshot(device, Some(&material_view)) {
            redstone_diag::log(
                Level::Warn,
                format!(
                    "[dx12-native] dx12RtDispatchPathTrace: material lookup upload failed, \
                     using default albedo: {error}"
                ),
            );
        }
        // LabPBR sidecar atlases (`t12` `_s`, `t13` `_n`): upload the pending pair once per
        // generation pushed by `dx12RtPathTraceSetLabPbrAtlases` on this open command list, then
        // leave it untouched until the next resource-reload rebuild.
        if *path_trace_labpbr_generation != pipeline.labpbr_generation() {
            let specular = path_trace_labpbr_specular.as_deref();
            let normal = path_trace_labpbr_normal.as_deref();
            let mut failed = None;
            for (is_normal, bytes) in [(false, specular), (true, normal)] {
                if let Err(error) = pipeline.upload_labpbr_atlas(
                    device,
                    &mut encoder.context,
                    is_normal,
                    *path_trace_labpbr_width,
                    *path_trace_labpbr_height,
                    bytes,
                    *path_trace_labpbr_generation,
                ) {
                    failed = Some((is_normal, error));
                    break;
                }
            }
            match failed {
                None => {
                    if *path_trace_labpbr_logged_generation != *path_trace_labpbr_generation {
                        *path_trace_labpbr_logged_generation = *path_trace_labpbr_generation;
                        *path_trace_labpbr_warned = false;
                        let emissive_bound = pipeline.labpbr_emissive().is_some();
                        evidence(format!(
                            "[dx12-native] path-trace LabPBR sidecar atlases bound: \
                             generation={} size={}x{} specular={} normal={} emissive={} \
                             (t12/t13/t14, RGBA8_UNORM uploaded once; block-average fallback \
                             when absent)",
                            *path_trace_labpbr_generation,
                            *path_trace_labpbr_width,
                            *path_trace_labpbr_height,
                            if specular.is_some() {
                                "bound"
                            } else {
                                "absent"
                            },
                            if normal.is_some() { "bound" } else { "absent" },
                            if emissive_bound { "bound" } else { "absent" },
                        ));
                        evidence(format!(
                            "[dx12-native] LabPBR emissive atlas checked: t14 bound={} \
                             (separate RGBA8_UNORM atlas, R=G=B=_s alpha, A=255; shader reads \
                             .r; falls back to `_s` alpha when absent)",
                            emissive_bound
                        ));
                    }
                }
                Some((is_normal, error)) => {
                    if !*path_trace_labpbr_warned {
                        *path_trace_labpbr_warned = true;
                        redstone_diag::log(
                            Level::Warn,
                            format!(
                                "[dx12-native] dx12RtDispatchPathTrace: LabPBR {} sidecar \
                                 upload failed; block-average material fallback kept: {error}",
                                if is_normal { "_n" } else { "_s" }
                            ),
                        );
                    }
                }
            }
        }
        // Rebuild the packed light list + camera-centred grid only when the light-store content
        // revision or the exact camera position changed, and keep the payload in the reusable
        // cache (no per-frame `LightPayload` clone). The zero-light path returns `None` without
        // building or allocating.
        let camera = [camera_x, camera_y, camera_z];
        let light_key = path_trace_light_cache.refresh(lights, camera);
        if let Err(error) =
            pipeline.upload_lights_cached(set, path_trace_light_cache.payload(), light_key)
        {
            redstone_diag::log(
                Level::Warn,
                format!("[dx12-native] dx12RtDispatchPathTrace: light upload failed: {error}"),
            );
            return Ok(false);
        }
        // Diagnostic mirror at t6 (unchanged ABI/descriptor layout). The shader no longer reads
        // it: the boxes themselves are main-TLAS proxy cube instances uploaded by
        // `rt_path_trace_set_entity_boxes` and rebuilt into the TLAS by `dx12RtBuildScene`.
        let entity_key = redstone_rt::rtpso::EntityBoxUploadKey::new(
            *path_trace_entity_revision,
            path_trace_entity_boxes,
        );
        if let Err(error) =
            pipeline.upload_entity_boxes_cached(set, path_trace_entity_boxes, entity_key)
        {
            redstone_diag::log(
                Level::Warn,
                format!(
                    "[dx12-native] dx12RtDispatchPathTrace: entity proxy upload failed: {error}"
                ),
            );
        }
        let targets = redstone_rt::path_trace::PathTraceTargets {
            direct_diffuse,
            indirect_diffuse,
            direct_specular,
            indirect_specular,
        };
        // Bind the active TLAS slot's per-face hit-attribute snapshots (main + water) for this
        // dispatch. The views borrow `rt` for the duration of the call and are rewritten only when
        // a newer TLAS generation reuses its slot (the existing 4-slot rotation).
        let hit_attributes = rt.hit_attribute_binding();
        // Opt-in raw `_s` sample probe: `DX12_PT_LABPBR_DEBUG=1|rgb|alpha|metal` is packed into
        // LabPbrAtlasFlags.x bits 8..15, and the shader replaces only the opaque primary hit's
        // u10 emission RGB with the raw sidecar sample (read with `DX12_PT_EMISSION_DEBUG=1`).
        // `alpha`/`metal` modes read the t14 emissive atlas `.r` / the `_s` G channel; `alpha`
        // falls back to the sampled `_s` alpha only when the derived emissive atlas is unbound.
        // Unset/invalid is 0, which leaves the default emission path bit-exact.
        let labpbr_debug_mode = redstone_rt::rtpso::labpbr_debug_mode(
            std::env::var("DX12_PT_LABPBR_DEBUG").ok().as_deref(),
        );
        pipeline.set_labpbr_debug_mode(labpbr_debug_mode);
        let signal_mode = redstone_rt::path_trace::path_trace_signal_mode_from_env();
        pipeline.set_signal_mode_nrc_only(signal_mode.is_nrc_only());
        if !PATH_TRACE_SIGNAL_MODE_LOGGED.swap(true, Ordering::Relaxed) {
            evidence(format!(
                "[rt-path-trace] path signal mode={} env={} (auto|nrc enable nrc-only only when \
                 guided modulation, full-primary, debug views, DX12_PT_LABPBR_DEBUG and \
                 DX12_PT_RR_ALLOW are all off; full/all and every consumer request keep all four \
                 RR signals + RR guide writes)",
                signal_mode.label(),
                redstone_rt::path_trace::PATH_TRACE_SIGNAL_MODE_ENV,
            ));
        }
        if labpbr_debug_mode != 0 && !LABPBR_DEBUG_PROBE_LOGGED.swap(true, Ordering::Relaxed) {
            evidence(format!(
                "[rt-path-trace] LabPBR raw `_s` sample probe active: env=DX12_PT_LABPBR_DEBUG \
                 mode={} ({}); opaque primary hits write the sampled {} into u10 emission RGB \
                 with alpha=1 (covered sentinel); view with DX12_PT_EMISSION_DEBUG=1",
                labpbr_debug_mode,
                redstone_rt::rtpso::labpbr_debug_mode_name(labpbr_debug_mode),
                match labpbr_debug_mode {
                    redstone_rt::rtpso::PATH_TRACE_LABPBR_DEBUG_ALPHA =>
                        "t14 emissive atlas R (falls back to `_s` alpha)",
                    redstone_rt::rtpso::PATH_TRACE_LABPBR_DEBUG_METAL => "`_s` green replicated",
                    _ => "`_s` RGB",
                }
            ));
        }
        encoder.gpu_pass_begin(gpu_timing, device, GpuPass::PathTrace);
        let traced = redstone_rt::path_trace::dispatch(
            device,
            &mut encoder.context,
            pipeline,
            rt,
            hit_attributes,
            atlas,
            targets,
            uniforms,
            uniform_offset,
            width,
            height,
        );
        encoder.gpu_pass_end(gpu_timing, GpuPass::PathTrace);
        match traced {
            Ok(()) => {
                // Stage-C: consume the four raw path-trace signals through AMD RR whenever the
                // shipped RR route has a valid camera/jitter and the shared G-buffer guides exist
                // for this size. Native-owned denoised outputs are copied back over the caller's
                // four targets, so Java's preview (and any future RR-aware composite) reads the
                // denoised signals without a new ABI surface. Raw signals remain intact if RR is
                // unavailable or fails.
                //
                // Guided-modulation opt-in (`DX12_PT_GUIDED_MODULATION=1`): the preview modulates
                // the raster carrier with the four path buckets, and RR's spatially structured
                // denoised buckets ghosted that carrier in the flatbox A/B while the raw buckets
                // were clean. Skip the RR dispatch so the preview reads the raw path signals;
                // `DX12_PT_RR_ALLOW=1` opts back in, `DX12_PT_RR_BYPASS=1` forces raw for any
                // preview mode (diagnostic). Default (modulation off) and full-primary/NRC are
                // unchanged: they keep the RR-denoised signals.
                if let Some(reason) = redstone_ffx::rayregen::path_trace_rr_bypass() {
                    if !PATH_TRACE_RR_BYPASS_LOGGED.swap(true, Ordering::Relaxed) {
                        evidence(format!(
                            "[rt-denoise] path-trace 4-signal RR bypassed: {reason}; raw path \
                             signals kept for this frame's preview (no RR dispatch, no denoised \
                             writeback)"
                        ));
                    }
                } else if let Some(camera) = *last_denoise_camera {
                    let guides = gbuffer
                        .ready()
                        .then(|| gbuffer.guide_slot())
                        .flatten()
                        .filter(|slot| {
                            [
                                &slot.normals,
                                &slot.diffuse_albedo,
                                &slot.specular_albedo,
                                &slot.linear_depth,
                                &slot.motion,
                            ]
                            .iter()
                            .all(|texture| texture.width() == width && texture.height() == height)
                        });
                    if let Some(slot) = guides {
                        if ensure_path_trace_rr_outputs(
                            device,
                            rt_path_trace_rr_outputs,
                            width,
                            height,
                        ) {
                            let (outputs, _, _) =
                                rt_path_trace_rr_outputs.as_ref().expect("ensured above");
                            let mut ready = true;
                            for output in outputs {
                                if let Err(error) = encoder
                                    .context
                                    .transition_texture(output, ResourceUse::UnorderedAccess)
                                {
                                    redstone_diag::log(
                                        Level::Warn,
                                        format!(
                                            "[dx12-native] path-trace RR output transition failed; \
                                             raw preview kept: {error}"
                                        ),
                                    );
                                    ready = false;
                                    break;
                                }
                            }
                            if ready {
                                let guides = redstone_ffx::rayregen::GbufferGuides {
                                    normals: &slot.normals,
                                    diffuse_albedo: &slot.diffuse_albedo,
                                    specular_albedo: &slot.specular_albedo,
                                    linear_depth: &slot.linear_depth,
                                    motion: &slot.motion,
                                };
                                // PT-01: the path raygen's u7..u9 guides were written by the
                                // dispatch immediately above on this same command list. Hand
                                // them to RR in place of the raster normal/albedo views; depth
                                // and motion still come from the shared G-buffer. Before the
                                // guides exist or after a size mismatch, `None` selects the
                                // existing raster G-buffer guides unchanged.
                                let path_guides = pipeline.path_rr_guides().and_then(
                                    |(normals, diffuse_albedo, specular_albedo)| {
                                        [normals, diffuse_albedo, specular_albedo]
                                            .iter()
                                            .all(|texture| {
                                                texture.width() == width
                                                    && texture.height() == height
                                            })
                                            .then_some(redstone_ffx::rayregen::PathPrimaryGuides {
                                                normals,
                                                diffuse_albedo,
                                                specular_albedo,
                                            })
                                    },
                                );
                                // Open the RR span before `inputs` borrows the encoder context.
                                encoder.gpu_pass_begin(gpu_timing, device, GpuPass::PathTraceRr);
                                let mut inputs = redstone_ffx::rayregen::PathTraceDenoiseInputs {
                                    context: &mut encoder.context,
                                    guides,
                                    path_guides,
                                    signals_in: [
                                        direct_diffuse,
                                        direct_specular,
                                        indirect_diffuse,
                                        indirect_specular,
                                    ],
                                    signals_out: [
                                        &outputs[0],
                                        &outputs[1],
                                        &outputs[2],
                                        &outputs[3],
                                    ],
                                    render_size: (width, height),
                                    camera,
                                    jitter: *last_denoise_jitter,
                                    reset: motion_reset,
                                };
                                let mut result = rayregen_path_trace
                                    .dispatch_path_trace(device.raw_device(), &mut inputs);
                                if matches!(result, Err(FfxError::ContextRecreateRequired { .. })) {
                                    // Resolution growth cannot be covered by the existing RR
                                    // context. Wait for the GPU, destroy the old context and
                                    // recreate it at the new render size in the same frame.
                                    if let Err(error) = device.wait_idle(None) {
                                        redstone_diag::log(
                                            Level::Warn,
                                            format!(
                                                "[dx12-native] path-trace RR idle before recreate \
                                                 failed: {error}"
                                            ),
                                        );
                                    }
                                    rayregen_path_trace.shutdown();
                                    result = rayregen_path_trace
                                        .dispatch_path_trace(device.raw_device(), &mut inputs);
                                }
                                encoder.gpu_pass_end(gpu_timing, GpuPass::PathTraceRr);
                                // FFX leaves its own root signature/descriptor heap bound even on
                                // failure; restore the engine's draw state before any further
                                // transitions/copies and before Java's preview pipeline.
                                encoder.context.rebind_own_draw_state();
                                for output in outputs {
                                    let _ = encoder
                                        .context
                                        .transition_texture(output, ResourceUse::ShaderRead);
                                }
                                match result {
                                    Ok(_) => {
                                        let raw_targets = [
                                            direct_diffuse,
                                            direct_specular,
                                            indirect_diffuse,
                                            indirect_specular,
                                        ];
                                        encoder.gpu_pass_begin(
                                            gpu_timing,
                                            device,
                                            GpuPass::PathTraceRrCopy,
                                        );
                                        for (index, raw) in raw_targets.iter().enumerate() {
                                            if let Err(error) =
                                                encoder.context.copy_texture_to_texture(
                                                    &outputs[index],
                                                    raw,
                                                    0,
                                                    0,
                                                    0,
                                                    0,
                                                    0,
                                                    0,
                                                    width,
                                                    height,
                                                )
                                            {
                                                redstone_diag::log(
                                                    Level::Warn,
                                                    format!(
                                                        "[dx12-native] path-trace RR writeback {index} \
                                                         failed; raw/partial preview used: {error}"
                                                    ),
                                                );
                                                break;
                                            }
                                        }
                                        encoder.gpu_pass_end(gpu_timing, GpuPass::PathTraceRrCopy);
                                        for raw in raw_targets {
                                            let _ = encoder
                                                .context
                                                .transition_texture(raw, ResourceUse::ShaderRead);
                                        }
                                    }
                                    Err(error) => {
                                        redstone_diag::log(
                                            Level::Warn,
                                            format!(
                                                "[dx12-native] path-trace RR skipped; raw preview \
                                                 kept: {error}"
                                            ),
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
                *path_trace_indirect = Some(PathTraceIndirectSource {
                    handle: indirect_diffuse_texture,
                    width,
                    height,
                });
                Ok(true)
            }
            Err(error) => {
                redstone_diag::log(
                    Level::Warn,
                    format!("[dx12-native] dx12RtDispatchPathTrace: {error}"),
                );
                Ok(false)
            }
        }
    }

    /// `dx12RtPathTraceGuideCopy`: copy the pipeline-owned dedicated first-bounce guide (`u6`,
    /// RGBA8_UNORM, written by the path raygen and never read or written by RR) into the Java
    /// preview pass's own texture on the same command list. Returns `Ok(false)` when no dedicated
    /// guide exists yet or the copy cannot be recorded; the Java composite then falls back to the
    /// legacy in-band alpha decoding for that frame.
    fn rt_path_trace_copy_guide(
        &mut self,
        ctx: u64,
        guide_texture: u64,
    ) -> Result<bool, BridgeError> {
        let Bridge {
            session,
            encoders,
            objects,
            ..
        } = self;
        let session = session.as_ref().ok_or(BridgeError::NotInitialized)?;
        let encoder = require_encoder_mut(encoders, objects, ctx)?;
        let Some(pipeline) = session.rt_path_trace.as_ref() else {
            return Ok(false);
        };
        let Some(source) = pipeline.primary_guide() else {
            return Ok(false);
        };
        let destination = as_texture(objects.get(guide_texture)?, guide_texture)?;
        let (width, height) = match path_trace_guide_copy_extent(
            source.description().width(),
            source.description().height(),
            source.description().format().ordinal(),
            destination.description().width(),
            destination.description().height(),
            destination.description().format().ordinal(),
        ) {
            Ok(extent) => extent,
            Err(message) => {
                redstone_diag::log(
                    Level::Warn,
                    format!(
                        "[dx12-native] dx12RtPathTraceGuideCopy: {message}; legacy guide alphas kept"
                    ),
                );
                return Ok(false);
            }
        };
        // `copy_texture_to_texture` validates the region and transitions the source
        // (ShaderRead -> CopySource -> Common) and the destination (-> CopyDest -> Common); the
        // next path-trace dispatch transitions the guide back to UAV, and Java's
        // pushDescriptors transitions its preview target to ShaderRead before sampling it.
        if let Err(error) = encoder.context.copy_texture_to_texture(
            source,
            destination,
            0,
            0,
            0,
            0,
            0,
            0,
            width,
            height,
        ) {
            redstone_diag::log(
                Level::Warn,
                format!(
                    "[dx12-native] dx12RtPathTraceGuideCopy: copy failed; legacy guide alphas kept: \
                     {error}"
                ),
            );
            return Ok(false);
        }
        counter!("rt.path_trace.guide_copy").inc();
        Ok(true)
    }

    /// `dx12RtPathTraceEmissionCopy`: copy the pipeline-owned dedicated RGBA16F additive
    /// primary-emission channel (`u10`, written by the path raygen and never read or written by
    /// RR) into the Java preview pass's own texture on the same open command list. Returns
    /// `Ok(false)` when the channel or copy is unavailable; the preview then disables the
    /// emission addition for that frame (non-emissive pixels are unchanged).
    fn rt_path_trace_copy_emission(
        &mut self,
        ctx: u64,
        emission_texture: u64,
    ) -> Result<bool, BridgeError> {
        let Bridge {
            session,
            encoders,
            objects,
            ..
        } = self;
        let session = session.as_ref().ok_or(BridgeError::NotInitialized)?;
        let encoder = require_encoder_mut(encoders, objects, ctx)?;
        let Some(pipeline) = session.rt_path_trace.as_ref() else {
            return Ok(false);
        };
        let Some(source) = pipeline.primary_emission() else {
            return Ok(false);
        };
        let destination = as_texture(objects.get(emission_texture)?, emission_texture)?;
        let (width, height) = match path_trace_emission_copy_extent(
            source.description().width(),
            source.description().height(),
            source.description().format().ordinal(),
            destination.description().width(),
            destination.description().height(),
            destination.description().format().ordinal(),
        ) {
            Ok(extent) => extent,
            Err(message) => {
                redstone_diag::log(
                    Level::Warn,
                    format!(
                        "[dx12-native] dx12RtPathTraceEmissionCopy: {message}; emission addition disabled for this frame"
                    ),
                );
                return Ok(false);
            }
        };
        if let Err(error) = encoder.context.copy_texture_to_texture(
            source,
            destination,
            0,
            0,
            0,
            0,
            0,
            0,
            width,
            height,
        ) {
            redstone_diag::log(
                Level::Warn,
                format!(
                    "[dx12-native] dx12RtPathTraceEmissionCopy: copy failed; emission addition disabled for this frame: {error}"
                ),
            );
            return Ok(false);
        }
        counter!("rt.path_trace.emission_copy").inc();
        Ok(true)
    }

    /// `dx12RtPathTraceSpecularGuideCopy`: copy the pipeline-owned path-primary RR specular-
    /// albedo guide (`u9`, RGBA16F, `rgb = sqrt(saturate(F0.rgb))` full coloured F0, alpha 1)
    /// into the Java preview pass's own texture on the same open command list. RR only reads
    /// `u9` as a guide (never writes it), so the copy is the raygen's unfiltered F0. Returns
    /// `Ok(false)` when the guide or copy is unavailable; the preview then keeps the scalar
    /// 7-bit F0 from `u6` / the legacy alphas replicated across RGB.
    fn rt_path_trace_copy_specular_guide(
        &mut self,
        ctx: u64,
        specular_texture: u64,
    ) -> Result<bool, BridgeError> {
        let Bridge {
            session,
            encoders,
            objects,
            ..
        } = self;
        let session = session.as_ref().ok_or(BridgeError::NotInitialized)?;
        let encoder = require_encoder_mut(encoders, objects, ctx)?;
        let Some(pipeline) = session.rt_path_trace.as_ref() else {
            return Ok(false);
        };
        let Some(source) = pipeline.path_rr_specular_guide() else {
            return Ok(false);
        };
        let destination = as_texture(objects.get(specular_texture)?, specular_texture)?;
        let (width, height) = match path_trace_specular_guide_copy_extent(
            source.description().width(),
            source.description().height(),
            source.description().format().ordinal(),
            destination.description().width(),
            destination.description().height(),
            destination.description().format().ordinal(),
        ) {
            Ok(extent) => extent,
            Err(message) => {
                redstone_diag::log(
                    Level::Warn,
                    format!(
                        "[dx12-native] dx12RtPathTraceSpecularGuideCopy: {message}; scalar u6 F0 kept"
                    ),
                );
                return Ok(false);
            }
        };
        if let Err(error) = encoder.context.copy_texture_to_texture(
            source,
            destination,
            0,
            0,
            0,
            0,
            0,
            0,
            width,
            height,
        ) {
            redstone_diag::log(
                Level::Warn,
                format!(
                    "[dx12-native] dx12RtPathTraceSpecularGuideCopy: copy failed; scalar u6 F0 kept: {error}"
                ),
            );
            return Ok(false);
        }
        counter!("rt.path_trace.specular_guide_copy").inc();
        Ok(true)
    }

    /// `dx12RtRadianceStats` / `dx12RtReflectionStats`: blocking five-band readback.
    fn rt_band_stats(
        &mut self,
        texture: u64,
        tag: &str,
        label: &str,
        what: &'static str,
    ) -> Result<Option<String>, BridgeError> {
        let Bridge {
            session, objects, ..
        } = self;
        let Some(session) = session.as_mut() else {
            redstone_diag::log(
                Level::Warn,
                format!("[dx12-native] {what}: no device session"),
            );
            return Ok(None);
        };
        let texture = match objects.get(texture) {
            Ok(Object::Texture(texture)) => texture,
            Ok(other) => {
                redstone_diag::log(
                    Level::Warn,
                    format!(
                        "[dx12-native] {what}: handle is a {}, not a texture",
                        other.kind()
                    ),
                );
                return Ok(None);
            }
            Err(error) => {
                redstone_diag::log(Level::Warn, format!("[dx12-native] {what}: {error}"));
                return Ok(None);
            }
        };
        match redstone_rt::stats::band_stats(&session.device, texture, tag, label) {
            Ok(report) => {
                redstone_diag::evidence(format!("{what}: {}", report.summary));
                Ok(Some(report.summary))
            }
            Err(error) => {
                redstone_diag::log(Level::Warn, format!("[dx12-native] {what}: {error}"));
                Ok(None)
            }
        }
    }

    /// `dx12RtGlassMask`: rasterize the collected glass triangles at the camera's viewProj.
    fn rt_glass_mask(&self, view_proj: &[f32; 16], width: i32, height: i32) -> i32 {
        if width <= 0 || height <= 0 || !view_proj.iter().all(|value| value.is_finite()) {
            return -1;
        }
        match &self.session {
            Some(session) => session.rt.glass().rasterize(view_proj, width, height),
            None => 0,
        }
    }

    /// `dx12RtGbufferConfigure`: the driver-managed G-buffer enable latch.
    ///
    /// This never creates a session: the driver calls it from the in-world path, after
    /// `dx12CreateDevice`. A call before the device exists is remembered nowhere (there is no GPU
    /// to build guides with) and is logged.
    fn gbuffer_configure(&mut self, enabled: bool) -> Result<(), BridgeError> {
        match self.session.as_mut() {
            Some(session) => {
                if session.gbuffer.set_enabled(enabled) {
                    evidence(format!(
                        "gbuffer: enabled={} (automatic guide set while rt_denoise=1; not a user \
                         switch)",
                        u8::from(enabled)
                    ));
                }
                Ok(())
            }
            None => {
                redstone_diag::log(
                    Level::Warn,
                    format!(
                        "[dx12-native] dx12RtGbufferConfigure({}): ignored before dx12CreateDevice",
                        u8::from(enabled)
                    ),
                );
                Ok(())
            }
        }
    }

    /// `dx12RtGbufferFrame`: record this frame's guide dispatch on the encoder's open list.
    ///
    /// The ABI carries colour, visibility, the water mask and the camera block. The real depth is
    /// the texture the mask dispatch received (`Session::rt_depth`) and the motion guide is this
    /// frame's shared FSR4 capture MV texture -- the exact texture the frozen C++ G-buffer
    /// consumes (`ngxDlssGetCapturedInputs(ctx).mv`), so the guide line reports `motion=REAL`
    /// whenever the capture for this frame exists.
    #[allow(clippy::too_many_arguments)]
    fn gbuffer_frame(
        &mut self,
        ctx: u64,
        colour: u64,
        visibility: u64,
        water_mask: u64,
        camera: &[f32],
        width: u32,
        height: u32,
    ) -> Result<bool, BridgeError> {
        let Bridge {
            session,
            encoders,
            objects,
            last_denoise_camera,
            last_denoise_jitter,
            ..
        } = self;
        let Some(session) = session.as_mut() else {
            redstone_diag::log(
                Level::Warn,
                "[dx12-native] dx12RtGbufferFrame: no device session",
            );
            return Ok(false);
        };
        if !session.gbuffer.enabled() {
            redstone_diag::log(
                Level::Warn,
                "[dx12-native] dx12RtGbufferFrame: pass is disabled (no consumer)",
            );
            return Ok(false);
        }
        let block = match redstone_rt::gbuffer::CameraBlock::parse(camera) {
            Ok(block) => block,
            Err(error) => {
                redstone_diag::log(
                    Level::Warn,
                    format!("[dx12-native] dx12RtGbufferFrame: {error}"),
                );
                return Ok(false);
            }
        };
        let colour = optional_texture(objects, colour, "dx12RtGbufferFrame colour")?;
        let visibility = optional_texture(objects, visibility, "dx12RtGbufferFrame visibility")?;
        let water_mask = optional_texture(objects, water_mask, "dx12RtGbufferFrame water mask")?;
        // The G-buffer is now also the single owner of the camera/jitter contract for the
        // four-signal path-trace RR route. Previously these fields were only populated by the
        // legacy single-signal RR dispatch, which couples path-trace RR to a pass it replaces.
        *last_denoise_camera = Some(
            redstone_ffx::rayregen::RtDenoiseCamera::new(
                block.view,
                block.projection,
                block.position,
                block.light_direction,
            )
            .with_history(block.view_proj, block.inv_view_proj, block.prev_view_proj),
        );
        let depth_handle = session.rt_depth;
        let Session {
            device,
            gbuffer,
            rt,
            capture,
            rt_surface_class,
            gpu_timing,
            ..
        } = session;
        let captured = capture.captured_any(capture.frame_id());
        if let Some(view) = &captured {
            *last_denoise_jitter = view.frame.camera.jitter;
        }
        // Path-trace-owned frames do not dispatch the legacy mask pass, so `rt_depth` is unset.
        // The same frame's capture depth is the authoritative real depth guide; prefer a mask
        // depth when present (legacy path) and fall back to capture depth otherwise.
        let depth = depth_handle
            .and_then(|handle| match objects.get(handle) {
                Ok(Object::Texture(texture)) => Some(texture),
                _ => None,
            })
            .or_else(|| captured.as_ref().map(|view| view.depth));
        // The C++ G-buffer fails the frame without the capture MV; the Rust pass degrades to the
        // zero guide on the first frames instead, and the provenance line says so. The capture MV
        // is at the render size (it is the same frame's capture), so only bind it when the sizes
        // agree: an OOB `Load` would silently read zeros.
        let motion = captured
            .as_ref()
            .map(|view| view.mv)
            .filter(|mv| mv.width() == width && mv.height() == height);
        let encoder = encoders.get_mut(ctx)?;
        // The surface-class mask is opt-in (`DX12_RT_SURFACE_CLASS=1`, default off): when off no
        // classifier pipeline is built or dispatched and the G-buffer uses the shipped depth rule
        // (`class=OFF(depth-rule)`). When on it must be recorded before the guide dispatch
        // consumes it, on the same list; any skip/failure is fail-open (`class=MISSING`).
        let surface_class = if gbuffer.depth_policy().surface_class {
            match depth {
                Some(depth) => match rt_surface_class.dispatch(
                    device,
                    &mut encoder.context,
                    rt,
                    depth,
                    &block,
                    width,
                    height,
                ) {
                    Ok(class) => class,
                    Err(error) => {
                        redstone_rt::surface_class::log_skip(&format!(
                            "dispatch failed ({error}); the G-buffer uses the depth fallback"
                        ));
                        None
                    }
                },
                None => None,
            }
        } else {
            None
        };
        let inputs = redstone_rt::gbuffer::GbufferInputs {
            depth,
            motion,
            visibility,
            colour,
            water_mask,
            surface_class,
        };
        // The maskless G-buffer call is the path-trace-owned route (legacy always passes a real
        // visibility texture). It must use real previous view depth, not the legacy parity
        // shortcut, or RR waits/ghosts on a garbage motionVectors.z.
        let path_trace_guides = visibility.is_none();
        let materials = rt.material_view();
        encoder.gpu_pass_begin(gpu_timing, device, GpuPass::Gbuffer);
        let framed = gbuffer.frame(
            device,
            &mut encoder.context,
            inputs,
            Some(materials),
            &block,
            width,
            height,
            path_trace_guides,
        );
        encoder.gpu_pass_end(gpu_timing, GpuPass::Gbuffer);
        match framed {
            Ok(_) => Ok(true),
            Err(error) => {
                redstone_diag::log(
                    Level::Warn,
                    format!("[dx12-native] dx12RtGbufferFrame: {error}"),
                );
                Ok(false)
            }
        }
    }

    /// `dx12RtGbufferStatus`: the status/provenance line plus the one-shot guide readback.
    fn gbuffer_status(&mut self) -> String {
        match self.session.as_mut() {
            Some(session) => session.gbuffer.status_with_readback(&session.device),
            None => "gbuffer enabled=0 frames=0 fail=0 0x0 water=absent | gbuffer: no device \
                     session"
                .to_owned(),
        }
    }

    /// `dx12RtHandDenoiseConfigure`: enabled + strength percentage, without creating a session.
    fn hand_configure(&mut self, enabled: bool, strength_percent: i32) -> Result<(), BridgeError> {
        match self.session.as_mut() {
            Some(session) => {
                session.hand_denoise.configure(enabled, strength_percent);
                Ok(())
            }
            None => {
                redstone_diag::log(
                    Level::Warn,
                    format!(
                        "[dx12-native] dx12RtHandDenoiseConfigure({}, {strength_percent}): \
                         ignored before dx12CreateDevice",
                        u8::from(enabled)
                    ),
                );
                Ok(())
            }
        }
    }

    /// `dx12RtHandDenoiseDispatch`: record the two-pass hand denoise on the open list.
    ///
    /// The depth guide is the mask's remembered depth texture; when the session's G-buffer matches
    /// the dispatch size its normals (and, if no raw depth exists, its linear depth) guide the
    /// bilateral. Everything missing degrades through `Filter.w` and is logged in the evidence line.
    #[allow(clippy::too_many_arguments)]
    fn hand_dispatch(
        &mut self,
        ctx: u64,
        visibility: u64,
        output: u64,
        camera: &[f32],
        width: u32,
        height: u32,
    ) -> Result<bool, BridgeError> {
        let Bridge {
            session,
            encoders,
            objects,
            ..
        } = self;
        let Some(session) = session.as_mut() else {
            redstone_diag::log(
                Level::Warn,
                "[dx12-native] dx12RtHandDenoiseDispatch: no device session",
            );
            return Ok(false);
        };
        if !session.hand_denoise.enabled() {
            session
                .hand_denoise
                .log_skip("rt_hand_denoise disabled (not pushed by the driver)");
            return Ok(false);
        }
        let block = match redstone_rt::gbuffer::CameraBlock::parse(camera) {
            Ok(block) => block,
            Err(error) => {
                session.hand_denoise.log_skip(&error.to_string());
                redstone_diag::log(
                    Level::Warn,
                    format!("[dx12-native] dx12RtHandDenoiseDispatch: {error}"),
                );
                return Ok(false);
            }
        };
        let visibility = texture_object(
            objects,
            texture_from_view_or_texture(objects, visibility)?,
            "dx12RtHandDenoiseDispatch visibility",
        )?;
        let output = texture_object(
            objects,
            texture_from_view_or_texture(objects, output)?,
            "dx12RtHandDenoiseDispatch output",
        )?;
        let Session {
            device,
            hand_denoise,
            gbuffer,
            rt_depth,
            gpu_timing,
            ..
        } = session;
        let size_matches =
            |texture: &Texture| texture.width() == width && texture.height() == height;
        let raw_depth = rt_depth.and_then(|handle| match objects.get(handle) {
            Ok(Object::Texture(texture)) if size_matches(texture) => Some(texture),
            _ => None,
        });
        // The oracle's stale-guide rule: the G-buffer must be ENABLED and have built a frame, not
        // merely have allocated textures, or the hand stage would read the last direct-diffuse
        // frame's guides after `rt_denoise` went back to 0.
        let (linear_depth, normals) = match gbuffer.guide_slot() {
            Some(slot) if gbuffer.ready() && size_matches(&slot.linear_depth) => {
                (Some(&slot.linear_depth), Some(&slot.normals))
            }
            _ => (None, None),
        };
        let camera = redstone_rt::hand_denoise::HandCamera::from_block(&block);
        let encoder = encoders.get_mut(ctx)?;
        encoder.gpu_pass_begin(gpu_timing, device, GpuPass::HandDenoise);
        let dispatched = hand_denoise.dispatch(
            device,
            &mut encoder.context,
            visibility,
            output,
            raw_depth,
            linear_depth,
            normals,
            &camera,
            width,
            height,
        );
        encoder.gpu_pass_end(gpu_timing, GpuPass::HandDenoise);
        match dispatched {
            Ok(()) => Ok(true),
            Err(error) => {
                hand_denoise.log_skip(&error.to_string());
                redstone_diag::log(
                    Level::Warn,
                    format!("[dx12-native] dx12RtHandDenoiseDispatch: {error}"),
                );
                Ok(false)
            }
        }
    }

    /// `dx12RtHandDenoiseStatus`: enabled/strength/radius/blend/frames/resets/size.
    fn hand_status(&self) -> String {
        match &self.session {
            Some(session) => session.hand_denoise.status_line(),
            None => "hand denoise enabled=0 strength=0.00 radius=1 (3x3) blend=0.00 frames=0 \
                     resets=0 size=0x0 | hand denoise: no device session"
                .to_owned(),
        }
    }

    // -- LabPBR materials + block lights (W4.10) ---------------------------

    /// `dx12RtxMaterialsSet`: replace the block table; reclassifies the glass set.
    fn materials_set(
        &mut self,
        block_ids: &[i32],
        rgb: &[f32],
        flags: &[i32],
    ) -> Result<(), BridgeError> {
        let Some(session) = self.session.as_mut() else {
            redstone_diag::log(
                Level::Warn,
                "[dx12-native] dx12RtxMaterialsSet: ignored before dx12CreateDevice",
            );
            return Ok(());
        };
        if !session.rt.set_materials(block_ids, rgb, flags) {
            redstone_diag::log(
                Level::Warn,
                format!(
                    "[dx12-native] dx12RtxMaterialsSet: rejected {} id(s), {} rgb word(s), {} \
                     flag(s)",
                    block_ids.len(),
                    rgb.len(),
                    flags.len()
                ),
            );
        }
        Ok(())
    }

    /// `dx12RtxMaterialsCount`: block-table rows (0 before a session).
    fn materials_count(&self) -> i32 {
        self.session
            .as_ref()
            .map_or(0, |session| session.rt.material_table_rows())
    }

    /// `dx12RtSectionMaterials`: store one node's 16³ block-id grid.
    fn section_materials(&mut self, node: i64, ids: &[i32]) -> Result<(), BridgeError> {
        let Some(session) = self.session.as_mut() else {
            redstone_diag::log(
                Level::Warn,
                "[dx12-native] dx12RtSectionMaterials: ignored before dx12CreateDevice",
            );
            return Ok(());
        };
        if !session.rt.set_material_grid(node, ids) {
            redstone_diag::log(
                Level::Warn,
                format!(
                    "[dx12-native] dx12RtSectionMaterials: node={node} has {} entries, need 4096",
                    ids.len()
                ),
            );
        }
        Ok(())
    }

    /// `dx12RtMaterialSections`: nodes with a material grid.
    fn material_sections(&self) -> i32 {
        self.session
            .as_ref()
            .map_or(0, |session| session.rt.material_sections())
    }

    /// `dx12RtMaterialAt`: block id at a world block position.
    fn material_at(&self, x: i32, y: i32, z: i32) -> i32 {
        self.session
            .as_ref()
            .map_or(0, |session| session.rt.material_at(x, y, z))
    }

    /// `dx12RtxMaterialAlbedoAt`: `[r,g,b,found]` at a world block position.
    fn material_albedo_at(&self, x: i32, y: i32, z: i32) -> [f32; 4] {
        self.session
            .as_ref()
            .map_or([0.0; 4], |session| session.rt.material_albedo_at(x, y, z))
    }

    /// `dx12RtxLightsConfigure`: feature switch + cap (clears the list when disabled).
    fn lights_configure(&mut self, enabled: bool, max: i32) -> Result<(), BridgeError> {
        let Some(session) = self.session.as_mut() else {
            redstone_diag::log(
                Level::Warn,
                "[dx12-native] dx12RtxLightsConfigure: ignored before dx12CreateDevice",
            );
            return Ok(());
        };
        if session.lights.configure(enabled, max) {
            evidence(format!(
                "[dx12-rtx] lights config: enabled={} max={max} (Remix port phase 1)",
                u8::from(enabled)
            ));
            session.last_light_count = usize::MAX;
        }
        Ok(())
    }

    /// `dx12RtxLightsSet`: replace the packed light list.
    fn lights_set(&mut self, count: i32, packed: &[f32]) -> Result<(), BridgeError> {
        let Some(session) = self.session.as_mut() else {
            redstone_diag::log(
                Level::Warn,
                "[dx12-native] dx12RtxLightsSet: ignored before dx12CreateDevice",
            );
            return Ok(());
        };
        if !session.lights.enabled() {
            return Ok(());
        }
        let stored = session.lights.set(count, packed);
        if stored != session.last_light_count {
            session.last_light_count = stored;
            if stored > 0 {
                let first =
                    &session.lights.data()[..stored * redstone_rt::lights::FLOATS_PER_LIGHT];
                evidence(format!(
                    "[dx12-rtx] lights buffer: count={stored} pos=({:.1},{:.1},{:.1}) \
                     rgb=({:.2},{:.2},{:.2}) intensity={:.2} range={:.1}",
                    first[0], first[1], first[2], first[3], first[4], first[5], first[6], first[7]
                ));
            } else {
                evidence("[dx12-rtx] lights buffer: count=0");
            }
        }
        Ok(())
    }

    /// `dx12RtxLightsCount`: stored lights (0 when the feature is off or before a session).
    fn lights_count(&self) -> i32 {
        self.session
            .as_ref()
            .map_or(0, |session| session.lights.count() as i32)
    }

    // -- ray tracing -------------------------------------------------------

    /// `dx12RunDxrSmokeTest`: the W4.0 DXR smoke milestone on the session device.
    ///
    /// The export returns a string and never throws — the oracle's contract, because Java logs it
    /// from the `Dx12Device` constructor and a throw there would abort device creation. A missing
    /// session, DXC or DXR tier therefore becomes a `DXR smoke: FAIL …` line, exactly like the
    /// oracle's `DXR smoke: skipped (no ID3D12Device5 / raytracing tier 0)`.
    ///
    /// `redstone_rt::dxr::run_smoke` creates its own command context and two-slot descriptor heap,
    /// so this call cannot disturb an in-flight frame's recording state or evict the session's
    /// persistent descriptors.
    fn run_dxr_smoke(&self) -> String {
        let Some(session) = self.session.as_ref() else {
            return "DXR smoke: skipped (no device session; dx12CreateDevice has not run)"
                .to_owned();
        };
        match redstone_rt::dxr::run_smoke(&session.device) {
            Ok(report) => report.line(),
            Err(error) => error.report_line(),
        }
    }

    // -- timestamp query pools ---------------------------------------------

    /// `dx12CreateQueryPool`: register a real D3D12 timestamp heap, or a CPU tombstone fallback.
    ///
    /// The oracle required `ensureDevice()` and returned `nullptr` when `CreateQueryHeap` failed,
    /// which is what crashed 26.4's `TimerQuery` during `Minecraft.<init>`
    /// (`Dx12GpuQueryPool` throws on a zero handle). The tombstone deliberately does not need a
    /// device and is the fallback for every failure, so **a positive size always yields a
    /// non-zero handle**; only a non-positive size is the Java-side bug that throws.
    fn create_query_pool(&mut self, size: i32) -> Result<u64, BridgeError> {
        let size = u32::try_from(size).map_err(|_| BridgeError::Argument {
            message: format!("dx12CreateQueryPool size must be positive (got {size})"),
        })?;
        if size == 0 {
            return Err(BridgeError::Argument {
                message: "dx12CreateQueryPool size must be positive (got 0)".to_owned(),
            });
        }
        let (kind, mode) = match self.session.as_ref() {
            Some(session) => match query_raw::QueryHeap::create(&session.device, size) {
                Ok(heap) => {
                    log_query_real_once(&heap.summary());
                    (QueryPoolKind::Real(Box::new(heap)), "real")
                }
                Err(error) => {
                    evidence(format!(
                        "[dx12-native] query pool: real D3D12 timestamp heap unavailable \
                         ({error}); using the W3 CPU tombstone"
                    ));
                    log_query_tombstone_once();
                    (QueryPoolKind::Tombstone, "tombstone")
                }
            },
            None => {
                // No session yet: the tombstone is a pure CPU object, so it is legal (and
                // crash-safe) to serve this export before `dx12CreateDevice`.
                log_query_tombstone_once();
                (QueryPoolKind::Tombstone, "tombstone")
            }
        };
        let handle = self.queries.insert(QueryPool {
            kind,
            size,
            writes: 0,
        });
        diag!(
            Level::Debug,
            "[dx12-native] createQueryPool ok handle=0x{handle:016X} size={size} mode={mode}"
        );
        counter!("native.query_pool.created").inc();
        Ok(handle)
    }

    /// `dx12WriteTimestamp`: record `EndQuery(TIMESTAMP)` into the encoder's open list, or count
    /// the write on a tombstone pool.
    ///
    /// A real pool needs a live encoder with an open list (the oracle's contract). A tombstone
    /// records nothing on the GPU, so it deliberately does not validate `ctx` — that is what
    /// keeps the export usable with no device and keeps a stray handle from crashing init.
    fn write_timestamp(&mut self, ctx: u64, pool: u64, index: i32) -> Result<(), BridgeError> {
        let Bridge {
            encoders,
            objects,
            queries,
            ..
        } = self;
        let index = u32::try_from(index).map_err(|_| BridgeError::Argument {
            message: format!("dx12WriteTimestamp index must not be negative (got {index})"),
        })?;
        let entry = queries.get_mut(pool)?;
        if index >= entry.size() {
            return Err(BridgeError::Argument {
                message: format!(
                    "dx12WriteTimestamp index {index} is out of range for a query pool of {} \
                     slot(s)",
                    entry.size()
                ),
            });
        }
        match &mut entry.kind {
            QueryPoolKind::Real(heap) => {
                let encoder = require_encoder_mut(encoders, objects, ctx)?;
                if !encoder.context.is_open() {
                    return Err(BridgeError::Command {
                        kind: "writeTimestamp",
                        source: CommandError::NoOpenList {
                            op: "writeTimestamp",
                        },
                    });
                }
                heap.write(&mut encoder.context, index)?;
                // Remember the slot until this encoder submits; a read of a written-but-abandoned
                // slot must stay `0` instead of resolving a query that was never performed.
                encoder.query_writes.push((pool, index));
            }
            QueryPoolKind::Tombstone => {}
        }
        entry.record_write();
        diag!(
            Level::Debug,
            "[dx12-native] writeTimestamp ok pool=0x{pool:016X} index={index} mode={}",
            if entry.is_tombstone() {
                "tombstone"
            } else {
                "real"
            }
        );
        Ok(())
    }

    /// `dx12ReadQueryValues`: resolve a range of timestamps, or return zeros for a tombstone.
    ///
    /// A GPU readback failure (device lost, fence timeout, map failure) is logged and degrades to
    /// zeros instead of throwing: this export is on the debug profiler's path inside
    /// `TimerQuery.getStatus`, and a timing read must never abort a frame. Argument errors
    /// (negative/out-of-range) still throw, because Java's `Dx12GpuQueryPool.ensureRange` is the
    /// only writer of those values.
    fn read_query_values(
        &mut self,
        pool: u64,
        start: i32,
        count: i32,
    ) -> Result<Vec<i64>, BridgeError> {
        let (size, tombstone) = {
            let entry = self.queries.get(pool)?;
            (entry.size(), entry.is_tombstone())
        };
        let start = u32::try_from(start).map_err(|_| BridgeError::Argument {
            message: format!("dx12ReadQueryValues start must not be negative (got {start})"),
        })?;
        let count = u32::try_from(count).map_err(|_| BridgeError::Argument {
            message: format!("dx12ReadQueryValues count must not be negative (got {count})"),
        })?;
        let end = u64::from(start) + u64::from(count);
        if end > u64::from(size) {
            return Err(BridgeError::Argument {
                message: format!(
                    "dx12ReadQueryValues range {start}..{end} exceeds pool size {size}"
                ),
            });
        }
        if count == 0 || tombstone {
            return Ok(vec![0; count as usize]);
        }
        let Bridge {
            session, queries, ..
        } = self;
        let session = session.as_ref().ok_or(BridgeError::NotInitialized)?;
        let entry = queries.get_mut(pool)?;
        let Some(heap) = entry.real_mut() else {
            return Ok(vec![0; count as usize]);
        };
        match heap.read(&session.device, &session.sync, start, count) {
            Ok(values) => Ok(values),
            Err(error) => {
                log_query_read_failure_once(&error);
                Ok(vec![0; count as usize])
            }
        }
    }

    /// `dx12ReadQueryValue`: the one-value form of [`Self::read_query_values`].
    fn read_query_value(&mut self, pool: u64, index: i32) -> Result<i64, BridgeError> {
        Ok(self
            .read_query_values(pool, index, 1)?
            .first()
            .copied()
            .unwrap_or(0))
    }

    /// `dx12DestroyQueryPool`: validate the handle and release the heap/readback (deferred while
    /// the GPU may still reference the heap).
    fn destroy_query_pool(&mut self, handle: u64) -> Result<(), BridgeError> {
        let pool = self.queries.take(handle)?;
        let defer = match self.session.as_ref() {
            Some(session) => should_defer_release(
                session.sync.open_lists(),
                session.sync.queue_fence_value(),
                session.device.fence().get_completed(),
            ),
            None => false,
        };
        if defer {
            let session = self.session.as_mut().ok_or(BridgeError::NotInitialized)?;
            let required_fence = {
                let Session { sync, retire, .. } = session;
                retire.retire(DeferredObject::QueryPool { handle, pool }, sync)
            };
            diag!(
                Level::Debug,
                "[dx12-native] destroy query pool deferred handle=0x{handle:016X} until queue \
                 fence {required_fence} (open lists or GPU work in flight)"
            );
            return Ok(());
        }
        self.release_query_pool(handle, pool)
    }

    /// Release one destroyed query pool (immediately, or from the deferred queue).
    fn release_query_pool(&mut self, handle: u64, pool: QueryPool) -> Result<(), BridgeError> {
        diag!(
            Level::Debug,
            "[dx12-native] destroy query pool handle=0x{handle:016X} {} writes={}",
            pool.description(),
            pool.writes
        );
        counter!("native.query_pool.destroyed").inc();
        drop(pool);
        Ok(())
    }

    // `dx12GetDeviceHandle` / `dx12GetQueueHandle` are **not** wired: returning the raw COM
    // pointer needs the `windows::core::Interface` trait, which this crate does not depend on.
    // They stay ABI v1 stubs until the W2 surface/FFX handoff adds a raw-handle accessor to
    // `redstone-gpu` (see `renderer/docs/JNI-BRIDGE.md`).
    // -- resource creation -------------------------------------------------

    fn create_texture(
        &mut self,
        usage: i32,
        format: i32,
        width: i32,
        height: i32,
        depth_or_layers: i32,
        mip_levels: i32,
    ) -> Result<u64, BridgeError> {
        self.ensure_session()?;
        let description = TextureDescription::from_java(
            format,
            width,
            height,
            depth_or_layers,
            mip_levels,
            usage,
        )
        .map_err(|source| BridgeError::Resource {
            kind: "create texture",
            source,
        })?;
        let Bridge {
            session, objects, ..
        } = self;
        let session = session.as_ref().ok_or(BridgeError::NotInitialized)?;
        let texture = Texture::create(&session.device, &description).map_err(|source| {
            BridgeError::Resource {
                kind: "create texture",
                source,
            }
        })?;
        let handle = objects.insert(Object::Texture(texture));
        if let Ok(Object::Texture(texture)) = objects.get(handle) {
            diag!(
                Level::Debug,
                "[dx12-native] createTexture ok handle=0x{handle:016X} name=\"{}\"",
                texture.debug_name()
            );
        }
        counter!("native.texture.created").inc();
        Ok(handle)
    }

    fn create_buffer(&mut self, usage: i32, size: i64) -> Result<u64, BridgeError> {
        let size = u64::try_from(size).map_err(|_| BridgeError::Argument {
            message: format!("dx12CreateBuffer size must be positive (got {size})"),
        })?;
        if size == 0 {
            return Err(BridgeError::Argument {
                message: "dx12CreateBuffer size must be positive (got 0)".to_owned(),
            });
        }
        self.ensure_session()?;
        let usage = BufferUsage::from_raw(usage.max(0) as u32);
        let description =
            BufferDescription::for_buffer(BRIDGE_BUFFER_STRIDE, size).map_err(|source| {
                BridgeError::Contract {
                    kind: "create buffer",
                    source,
                }
            })?;
        let Bridge {
            session, objects, ..
        } = self;
        let session = session.as_ref().ok_or(BridgeError::NotInitialized)?;
        let buffer = Buffer::create(&session.device, usage, description).map_err(|source| {
            BridgeError::Resource {
                kind: "create buffer",
                source,
            }
        })?;
        let handle = objects.insert(Object::Buffer(buffer));
        if let Ok(Object::Buffer(buffer)) = objects.get(handle) {
            diag!(
                Level::Debug,
                "[dx12-native] createBuffer ok handle=0x{handle:016X} name=\"{}\"",
                buffer.debug_name()
            );
        }
        counter!("native.buffer.created").inc();
        Ok(handle)
    }

    fn create_sampler(
        &mut self,
        address_u: i32,
        address_v: i32,
        min_filter: i32,
        mag_filter: i32,
        max_anisotropy: i32,
        max_lod: f32,
    ) -> Result<u64, BridgeError> {
        self.ensure_session()?;
        let description = SamplerDescription::from_java(
            address_u,
            address_v,
            min_filter,
            mag_filter,
            max_anisotropy.max(0) as u32,
            max_lod,
        );
        let Bridge {
            session, objects, ..
        } = self;
        let session = session.as_mut().ok_or(BridgeError::NotInitialized)?;
        let Session {
            device,
            sampler_heap,
            ..
        } = session;
        let sampler = sampler_heap
            .create_sampler(device, &description)
            .map_err(|source| BridgeError::Descriptor {
                kind: "create sampler",
                source,
            })?;
        let slot = sampler.slot();
        let handle = objects.insert(Object::Sampler(sampler));
        diag!(
            Level::Debug,
            "[dx12-native] createSampler ok handle=0x{handle:016X} slot={slot}"
        );
        counter!("native.sampler.created").inc();
        Ok(handle)
    }

    fn create_texture_view(
        &mut self,
        texture: u64,
        base_mip: i32,
        mip_levels: i32,
    ) -> Result<u64, BridgeError> {
        self.ensure_session()?;
        let Bridge {
            session, objects, ..
        } = self;
        let session = session.as_mut().ok_or(BridgeError::NotInitialized)?;
        let object = objects.get(texture)?;
        let kind = object.kind();
        let Object::Texture(source) = object else {
            return Err(BridgeError::WrongKind {
                handle: texture,
                expected: "texture",
                actual: kind,
            });
        };
        let (base, levels) = clamp_view_mips(source.description(), base_mip, mip_levels);
        let Session {
            device, srv_heap, ..
        } = session;
        let view = srv_heap
            .create_texture_srv(device, source, base, levels)
            .map_err(|source| BridgeError::Descriptor {
                kind: "create texture view",
                source,
            })?;
        let slot = view.slot().index();
        let handle = objects.insert(Object::TextureView { view, texture });
        diag!(
            Level::Debug,
            "[dx12-native] createTextureView ok handle=0x{handle:016X} srv={slot} base_mip={base} \
             mips={levels}"
        );
        counter!("native.texture_view.created").inc();
        Ok(handle)
    }

    // -- resource access ---------------------------------------------------

    fn map_buffer_ptr(
        &mut self,
        handle: u64,
        offset: u64,
        length: u64,
        access: MapAccess,
    ) -> Result<*mut u8, BridgeError> {
        let Bridge {
            session, objects, ..
        } = self;
        let object = objects.get_mut(handle)?;
        let kind = object.kind();
        let Object::Buffer(buffer) = object else {
            return Err(BridgeError::WrongKind {
                handle,
                expected: "buffer",
                actual: kind,
            });
        };
        match buffer.map(access, offset, length) {
            Ok(mut range) => {
                let pointer = range.as_mut_slice().as_mut_ptr();
                diag!(
                    Level::Debug,
                    "[dx12-native] mapBuffer ok handle=0x{handle:016X} offset={offset} \
                     length={length} access={access}"
                );
                Ok(pointer)
            }
            Err(error) => {
                // `Buffer` does not own the `Device` (`renderer/docs/DEVICE.md` §5), so a
                // device-lost HRESULT from Map is reported here, at the call site, and the DRED
                // report is appended to the Java error string.
                if error.is_device_lost() {
                    if let (Some(session), Some(hr)) = (session.as_ref(), error.hr()) {
                        let report = session.device.report_device_lost("mapBuffer", hr);
                        return Err(BridgeError::DeviceLost { report });
                    }
                }
                Err(BridgeError::Resource {
                    kind: "map buffer",
                    source: error,
                })
            }
        }
    }

    fn unmap(&mut self, handle: u64) -> Result<(), BridgeError> {
        let object = self.objects.get_mut(handle)?;
        let kind = object.kind();
        let Object::Buffer(buffer) = object else {
            return Err(BridgeError::WrongKind {
                handle,
                expected: "buffer",
                actual: kind,
            });
        };
        buffer.unmap();
        diag!(
            Level::Debug,
            "[dx12-native] unmapBuffer ok handle=0x{handle:016X}"
        );
        Ok(())
    }

    fn destroy(&mut self, handle: u64) -> Result<(), BridgeError> {
        let mut object = self.objects.take(handle)?;
        // A destroyed buffer must not stay mapped, whether it is released now or deferred: the
        // Java `ByteBuffer` handed out by `dx12MapBuffer` dies with the handle (`ABI.md`).
        if let Object::Buffer(buffer) = &mut object {
            buffer.unmap();
        }
        // A destroyed GUI target cannot be composited: drop the pushed overlay now so the frame
        // presents the world only until Java re-pushes (it does so every frame). The oracle kept
        // its raw `gHudTex` pointer across a resize, i.e. one frame of dangling state.
        if let Some(session) = self.session.as_mut() {
            if session.hud.clear_if(handle) {
                evidence(format!(
                    "[dx12-hud] overlay cleared: GUI target 0x{handle:016X} destroyed (Java \
                     re-pushes the new target before the next blit)"
                ));
            }
        }
        let defer = match self.session.as_ref() {
            Some(session) => should_defer_release(
                session.sync.open_lists(),
                session.sync.queue_fence_value(),
                session.device.fence().get_completed(),
            ),
            None => false,
        };
        if defer {
            let session = self.session.as_mut().ok_or(BridgeError::NotInitialized)?;
            let required_fence = {
                let Session { sync, retire, .. } = session;
                retire.retire(DeferredObject::Resource { handle, object }, sync)
            };
            diag!(
                Level::Debug,
                "[dx12-native] destroy deferred handle=0x{handle:016X} until queue fence \
                 {required_fence} (open lists or GPU work in flight)"
            );
            counter!("native.destroy.deferred").inc();
            return Ok(());
        }
        self.release_object(handle, object)
    }

    /// Release one queued deletion (immediately, or from the deferred queue).
    fn release_deferred(&mut self, deferred: DeferredObject) -> Result<(), BridgeError> {
        match deferred {
            DeferredObject::Resource { handle, object } => self.release_object(handle, object),
            DeferredObject::Pipeline { handle, pipeline } => {
                // Dropping the last `Arc` releases the PSOs and the root signature. The cache entry
                // was evicted when the handle was destroyed, so this is the only remaining owner.
                drop(pipeline);
                diag!(
                    Level::Debug,
                    "[dx12-native] destroy pipeline handle=0x{handle:016X} (deferred release)"
                );
                counter!("native.pipeline.destroyed").inc();
                Ok(())
            }
            DeferredObject::ComputePipeline { handle, pipeline } => {
                drop(pipeline);
                diag!(
                    Level::Debug,
                    "[dx12-native] destroy compute pipeline handle=0x{handle:016X} \
                     (deferred release)"
                );
                counter!("native.compute_pipeline.destroyed").inc();
                Ok(())
            }
            DeferredObject::QueryPool { handle, pool } => self.release_query_pool(handle, pool),
        }
    }

    /// Release one destroyed registry object (immediately, or from the deferred queue).
    fn release_object(&mut self, handle: u64, object: Object) -> Result<(), BridgeError> {
        match object {
            Object::Texture(texture) => {
                diag!(
                    Level::Debug,
                    "[dx12-native] destroy texture handle=0x{handle:016X} name=\"{}\"",
                    texture.debug_name()
                );
                counter!("native.texture.destroyed").inc();
            }
            Object::Buffer(buffer) => {
                diag!(
                    Level::Debug,
                    "[dx12-native] destroy buffer handle=0x{handle:016X} name=\"{}\"",
                    buffer.debug_name()
                );
                counter!("native.buffer.destroyed").inc();
            }
            Object::Sampler(sampler) => {
                let session = self.session.as_mut().ok_or(BridgeError::NotInitialized)?;
                session.sampler_heap.release(&sampler).map_err(|source| {
                    BridgeError::Descriptor {
                        kind: "release sampler slot",
                        source,
                    }
                })?;
                diag!(
                    Level::Debug,
                    "[dx12-native] destroy sampler handle=0x{handle:016X}"
                );
                counter!("native.sampler.destroyed").inc();
            }
            Object::TextureView { view, .. } => {
                let session = self.session.as_mut().ok_or(BridgeError::NotInitialized)?;
                session
                    .srv_heap
                    .release(&view)
                    .map_err(|source| BridgeError::Descriptor {
                        kind: "release texture-view slot",
                        source,
                    })?;
                diag!(
                    Level::Debug,
                    "[dx12-native] destroy texture view handle=0x{handle:016X}"
                );
                counter!("native.texture_view.destroyed").inc();
            }
        }
        Ok(())
    }

    /// Release every deferred object the GPU has finished with; returns the released count.
    ///
    /// The W2 contract is that nothing is released while a list is open and nothing before the
    /// fence it must outlive; `RetireQueue::flush` enforces both, and the sentinel back-fill
    /// happens here because this is a call site where the open-list count has dropped to 0.
    fn flush_deletes(&mut self) -> usize {
        let Some(session) = self.session.as_mut() else {
            return 0;
        };
        let completed = session.device.fence().get_completed();
        let released = {
            let Session { sync, retire, .. } = session;
            retire.flush(completed, sync)
        };
        let count = released.len();
        for deferred in released {
            counter!("native.destroy.flushed").inc();
            if let Err(error) = self.release_deferred(deferred) {
                diag!(
                    Level::Warn,
                    "[dx12-native] deferred release failed: {error}"
                );
            }
        }
        if count > 0 {
            diag!(
                Level::Debug,
                "[dx12-native] flushPendingDeletes: released={count} completed={completed}"
            );
        }
        count
    }

    /// Release every deferred object; the caller guarantees the GPU is idle and no list is open.
    fn drain_deletes(&mut self) -> usize {
        let Some(session) = self.session.as_mut() else {
            return 0;
        };
        let drained = {
            let Session { retire, .. } = session;
            retire.drain_all()
        };
        let count = drained.len();
        for deferred in drained {
            counter!("native.destroy.flushed").inc();
            if let Err(error) = self.release_deferred(deferred) {
                diag!(
                    Level::Warn,
                    "[dx12-native] deferred release failed: {error}"
                );
            }
        }
        if count > 0 {
            diag!(
                Level::Debug,
                "[dx12-native] drainPendingDeletes: released={count} (GPU idle)"
            );
        }
        count
    }

    // -- command encoders --------------------------------------------------

    fn create_command_encoder(&mut self) -> Result<u64, BridgeError> {
        self.ensure_session()?;
        let Bridge {
            session, encoders, ..
        } = self;
        let session = session.as_ref().ok_or(BridgeError::NotInitialized)?;
        let mut context =
            CommandContext::new(&session.device, session.sync.clone()).map_err(|source| {
                BridgeError::Command {
                    kind: "create command encoder",
                    source,
                }
            })?;
        // Default: leave the context's draw heap unset. Its first descriptor push lazily creates
        // a `DrawHeap` owned by this encoder alone, so another encoder's list begin can never
        // rewind this encoder's descriptor bump pointer. `DX12_DRAW_HEAP_SHARED=1` (strict `=1`,
        // read once) opts back into the legacy process-wide ring for A/B comparison. That path
        // binds the shared ring at every list begin (`dx12_device.cpp:1368`, `:2696-2697`), so
        // the root descriptor tables `dx12PushDescriptors` (W6) writes and `dx12SetPipeline` binds
        // belong to the same heap.
        let shared_opt_out = draw_heap_shared_opt_out();
        if !DRAW_HEAP_OWNERSHIP_LOGGED.swap(true, Ordering::Relaxed) {
            evidence(format!(
                "[dx12-native] draw heap ownership: {}",
                if shared_opt_out {
                    "shared session ring (DX12_DRAW_HEAP_SHARED=1 opt-out)"
                } else {
                    "per encoder (default; each drawing encoder lazily creates and owns its own \
                     DrawHeap)"
                }
            ));
        }
        if shared_opt_out {
            context.set_draw_heap(Arc::clone(&session.draw_heap));
        }
        let handle = encoders.insert(CommandEncoder {
            context,
            query_writes: Vec::new(),
            timing_key: NEXT_ENCODER_TIMING_KEY.fetch_add(1, Ordering::Relaxed),
        });
        diag!(
            Level::Debug,
            "[dx12-native] createCommandEncoder ok handle=0x{handle:016X} ring={RING_SLOTS} \
             allocator/list slots"
        );
        counter!("native.command_encoder.created").inc();
        Ok(handle)
    }

    /// Tear down an encoder: wait its last submission, close a stray list, drain deletes.
    fn destroy_command_encoder(&mut self, handle: u64) -> Result<(), BridgeError> {
        // Release an opt-in GPU timing capture owned by this encoder before the entry is taken:
        // its list will never be submitted, so its slot must go back to the ring without a resolve.
        if let Ok(encoder) = self.encoders.get(handle) {
            let timing_key = encoder.gpu_timing_key();
            if let Some(timers) = self
                .session
                .as_mut()
                .and_then(|session| session.gpu_timing.as_mut())
            {
                timers.abort_capture(timing_key);
            }
        }
        let encoder = self.encoders.take(handle)?;
        let result = {
            let session = self.session.as_ref().ok_or(BridgeError::NotInitialized)?;
            encoder
                .context
                .destroy(&session.device)
                .map_err(|source| BridgeError::Command {
                    kind: "destroy command encoder",
                    source,
                })
        };
        // `CommandContext::destroy` waited this context's last submission. When that also means
        // the whole queue is idle (no open list, every signalled value complete), the deferred
        // queue can be drained unconditionally — the oracle's `flushPendingDeletes(force=true)`
        // teardown path. Otherwise only the entries the completed fence provably covers go.
        let idle = self.session.as_ref().is_some_and(|session| {
            session.sync.open_lists() == 0
                && session.device.fence().get_completed() >= session.sync.queue_fence_value()
        });
        let flushed = if idle {
            self.drain_deletes()
        } else {
            self.flush_deletes()
        };
        diag!(
            Level::Debug,
            "[dx12-native] destroyCommandEncoder done handle=0x{handle:016X} flushed={flushed} \
             idle={idle}"
        );
        counter!("native.command_encoder.destroyed").inc();
        result
    }

    /// `dx12BeginCommandList` / `dx12BeginCommandListWithWait` (`wait = None` is the plain begin).
    fn begin_command_list(
        &mut self,
        handle: u64,
        wait_for_value: Option<u64>,
    ) -> Result<(), BridgeError> {
        let Bridge {
            session,
            encoders,
            objects,
            ..
        } = self;
        let session = session.as_ref().ok_or(BridgeError::NotInitialized)?;
        let encoder = require_encoder_mut(encoders, objects, handle)?;
        let result = match wait_for_value {
            Some(value) => encoder.context.begin_with_wait(&session.device, value),
            None => encoder.context.begin(&session.device),
        };
        result.map_err(|source| BridgeError::Command {
            kind: "begin command list",
            source,
        })?;
        diag!(
            Level::Debug,
            "[dx12-native] beginCommandList ok handle=0x{handle:016X} wait={} open={}",
            wait_for_value.unwrap_or(0),
            encoder.context.is_open()
        );
        Ok(())
    }

    fn end_command_list(&mut self, handle: u64) -> Result<(), BridgeError> {
        let Bridge {
            session,
            encoders,
            objects,
            ..
        } = self;
        let encoder = require_encoder_mut(encoders, objects, handle)?;
        let timing_key = encoder.gpu_timing_key();
        encoder
            .context
            .end()
            .map_err(|source| BridgeError::Command {
                kind: "end command list",
                source,
            })?;
        // An explicitly ended list is never executed by this bridge (`dx12Submit` skips a closed
        // list), so any opt-in GPU timing capture recorded on it is abandoned and its ring slot
        // freed here. Resolving queries that were never performed would be debug-layer ERROR 1319.
        if let Some(timers) = session.as_mut().and_then(|s| s.gpu_timing.as_mut()) {
            timers.abort_capture(timing_key);
        }
        diag!(
            Level::Debug,
            "[dx12-native] endCommandList ok handle=0x{handle:016X} open={}",
            encoder.context.is_open()
        );
        Ok(())
    }

    /// Close + `ExecuteCommandLists` + signal; returns the queue-fence value of this submit.
    ///
    /// The submit does not wait (the oracle's is non-blocking too): Java's `createFence` token
    /// waits for `dx12GetFenceValue` + 1 through `dx12WaitForFence`, exactly like the frozen C++
    /// DLL (`native/src/jni_bridge_p3.cpp:79-114`).
    fn submit_command_list(&mut self, handle: u64) -> Result<u64, BridgeError> {
        let (value, executed) = {
            let Bridge {
                session,
                encoders,
                objects,
                ..
            } = self;
            let session = session.as_mut().ok_or(BridgeError::NotInitialized)?;
            let encoder = require_encoder_mut(encoders, objects, handle)?;
            let was_open = encoder.context.is_open();
            let timing_key = encoder.gpu_timing_key();
            // Reap completed timing captures before a new capture can claim a slot. This is a
            // non-blocking `GetCompletedValue` comparison and does nothing when timing is off.
            if let Some(timers) = session.gpu_timing.as_mut() {
                timers.poll(&session.device);
            }
            // Opt-in GPU timing: record this capture's frame-end timestamp and its single
            // ResolveQueryData into the slot's readback slice on the same open list, so the
            // submit below carries the queries and their resolve atomically. No extra
            // submission and no wait: the ring is reaped later once this fence completes.
            let timing_planned = was_open
                && session.gpu_timing.as_mut().is_some_and(|timers| {
                    timers.resolve_before_submit(&mut encoder.context, timing_key)
                });
            match encoder.context.submit(&session.device) {
                Ok(ticket) => {
                    if !was_open {
                        // The list was already closed: W2 skips `ExecuteCommandLists`, so
                        // these timestamp writes were never performed and must stay
                        // unresolvable.
                        encoder.query_writes.clear();
                        if let Some(timers) = session.gpu_timing.as_mut() {
                            timers.abort_capture(timing_key);
                        }
                    } else if timing_planned {
                        if let Some(timers) = session.gpu_timing.as_mut() {
                            timers.on_submitted(timing_key, ticket.value());
                        }
                    }
                    (ticket.value(), was_open)
                }
                Err(source) => {
                    // The submission is in an unknown state; dropping the pending writes keeps
                    // a later read from claiming they were performed.
                    encoder.query_writes.clear();
                    if let Some(timers) = session.gpu_timing.as_mut() {
                        timers.abort_capture(timing_key);
                    }
                    return Err(BridgeError::Command {
                        kind: "submit command list",
                        source,
                    });
                }
            }
        };
        if executed {
            self.mark_query_writes_submitted(handle);
        }
        // The encoder's own retire queue holds the packed-copy staging blocks that `end()`
        // handed over while this list was still open. Nothing else flushes that queue: it was
        // only drained at `destroy_command_encoder`, so every packed copy leaked a 1 MiB UPLOAD
        // block for the whole session on the shared encoder. Flush it after the submit so the
        // normal fence-keyed retirement releases them as soon as the GPU is done.
        let context_released = match self.encoders.get_mut(handle) {
            Ok(encoder) => encoder.context.flush_deletes().len(),
            Err(_) => 0,
        };
        // The oracle records this submit's queue-fence value on the active surface's current
        // back buffer (`submitCommandList`, `dx12_device.cpp:2816-2824`), which is what makes
        // `acquire` wait only when the buffer it is about to reuse is still in flight.
        self.note_surface_submit(value);
        let flushed = self.flush_deletes() + context_released;
        let queue_fence = self
            .session
            .as_ref()
            .map_or(0, |session| session.sync.queue_fence_value());
        diag!(
            Level::Debug,
            "[dx12-native] submit ok handle=0x{handle:016X} fence={value} queue_fence={queue_fence} \
             flushed={flushed}"
        );
        counter!("native.command_encoder.submits").inc();
        Ok(value)
    }

    /// Mark the encoder's recorded timestamp slots as submitted on their pools.
    ///
    /// Only a submit that really executed the list reaches here (see `submit_command_list`), so a
    /// later resolve cannot reference a query whose `EndQuery` never reached the queue. A pool
    /// destroyed between the write and the submit is skipped: its handle is already stale and a
    /// read of it throws before any resolve.
    fn mark_query_writes_submitted(&mut self, encoder: u64) {
        let writes = match self.encoders.get_mut(encoder) {
            Ok(entry) => std::mem::take(&mut entry.query_writes),
            Err(_) => return,
        };
        if writes.is_empty() {
            return;
        }
        let mut marked = 0usize;
        for (pool, index) in writes {
            if let Ok(entry) = self.queries.get_mut(pool) {
                if let QueryPoolKind::Real(heap) = &mut entry.kind {
                    heap.mark_submitted(index);
                    marked += 1;
                }
            }
        }
        diag!(
            Level::Debug,
            "[dx12-native] submit: marked {marked} timestamp slot(s) submitted for encoder \
             0x{encoder:016X}"
        );
    }

    /// Record `value` as the acquire fence of the active surface's acquired back buffer.
    ///
    /// A submit that is not a surface frame (the resource/command self-tests, a compute-only
    /// pass) simply has no acquired buffer to record against; that is a debug line, not a
    /// failure, exactly like the oracle's `if (s)` guard.
    fn note_surface_submit(&mut self, value: u64) {
        let Some(handle) = self.active_surface else {
            return;
        };
        let Ok(surface) = self.surfaces.get_mut(handle) else {
            return;
        };
        match surface.note_submitted(value) {
            Ok(()) => diag!(
                Level::Debug,
                "[dx12-native] submit: recorded back-buffer fence value={value} surface=0x{handle:016X}"
            ),
            Err(error) => diag!(
                Level::Debug,
                "[dx12-native] submit: no acquired back buffer for fence value={value}: {error}"
            ),
        }
    }

    fn is_list_open(&self, handle: u64) -> Result<bool, BridgeError> {
        let encoder = require_encoder(&self.encoders, &self.objects, handle)?;
        Ok(encoder.is_open())
    }

    /// The current global queue-fence value (the oracle's `currentQueueFenceValue`).
    fn fence_value(&self, handle: u64) -> Result<u64, BridgeError> {
        require_encoder(&self.encoders, &self.objects, handle)?;
        Ok(self
            .session
            .as_ref()
            .map_or(0, |session| session.sync.queue_fence_value()))
    }

    /// Wait for the device queue fence; a timeout is `false`, not an exception.
    fn wait_for_fence(
        &mut self,
        handle: u64,
        value: u64,
        timeout_ns: u64,
    ) -> Result<bool, BridgeError> {
        let completed = {
            let Bridge {
                session,
                encoders,
                objects,
                ..
            } = self;
            let session = session.as_ref().ok_or(BridgeError::NotInitialized)?;
            require_encoder(encoders, objects, handle)?;
            let fence = session.device.fence();
            if fence.get_completed() >= value {
                true
            } else if timeout_ns == 0 {
                // `timeout = 0` is the ABI's non-blocking poll (vanilla's `GpuFence.awaitCompletion(0)`
                // retires staged buffers every frame). Answer it from `GetCompletedValue` instead of
                // creating a wait event per poll — the oracle's P60 fast path.
                diag!(
                    Level::Debug,
                    "[dx12-native] waitForFence poll value={value} completed={} -> false",
                    fence.get_completed()
                );
                false
            } else {
                match fence.wait(value, Some(Duration::from_nanos(timeout_ns))) {
                    Ok(()) => true,
                    Err(GpuError::FenceTimeout { completed, .. }) => {
                        diag!(
                            Level::Debug,
                            "[dx12-native] waitForFence TIMEOUT value={value} \
                             completed={completed} timeout_ns={timeout_ns}"
                        );
                        false
                    }
                    Err(error) => {
                        return Err(BridgeError::Command {
                            kind: "wait for fence",
                            source: CommandError::from(error),
                        });
                    }
                }
            }
        };
        self.flush_deletes();
        Ok(completed)
    }

    // -- graphics pipelines ------------------------------------------------

    /// `dx12CreateGraphicsPipeline`: parse → compile → reflect → W2 build → registry handle.
    ///
    /// Failure policy (the Java caller's contract):
    ///
    /// * a malformed descriptor throws (`BridgeError::PipelineDesc`) — the packer is the only
    ///   writer, so a silent zero handle would hide the packing bug;
    /// * a `D3DCompile` or `CreateGraphicsPipelineState` failure logs and returns `0`, which is
    ///   exactly what `Dx12Device.compilePipeline` handles as "pipeline skipped, non-fatal"
    ///   (the 26.4 depth-bounds/OIT optional pipelines rely on it);
    /// * a reflected-only pipeline (undeclared SRV/UAV, the ERROR 690 case) is skipped with the
    ///   oracle's policy line: this backend has no subpass/input-attachment binding path.
    fn create_graphics_pipeline(&mut self, bytes: &[u8]) -> Result<u64, BridgeError> {
        let parsed =
            graphics::parse_desc(bytes).map_err(|source| BridgeError::PipelineDesc { source })?;
        self.ensure_session()?;

        let vs_bytecode = match graphics::compile_stage("vertex", &parsed.vs_source, "vs_5_1") {
            Ok(bytecode) => bytecode,
            Err(error) => {
                report_pipeline_build_error(&error);
                return Ok(0);
            }
        };
        let ps_bytecode = match graphics::compile_stage("fragment", &parsed.ps_source, "ps_5_1") {
            Ok(bytecode) => bytecode,
            Err(error) => {
                report_pipeline_build_error(&error);
                return Ok(0);
            }
        };

        let extras =
            graphics::reflect_extra_registers(&vs_bytecode, &ps_bytecode, &parsed.bindings);
        if !extras.srv.is_empty() || !extras.uav.is_empty() {
            // The oracle's SKIP-POLICY: a shader that statically uses an SRV/UAV register the
            // binding table does not declare (26.4's subpassInput/input-attachment pipelines)
            // cannot be fed by this backend. Returning 0 keeps the frontend contract
            // "handle == 0 -> do not draw" instead of drawing NULL descriptors over the frame.
            evidence(format!(
                "[dx12-native] createGraphicsPipeline SKIP-POLICY extra_srv={:?} extra_uav={:?} \
                 (bindings={}): the shader uses registers the Java binding table does not declare; \
                 this backend has no subpass/input-attachment binding path, returning 0 so the \
                 frontend skips the pipeline (oracle finishGraphicsPipeline)",
                extras.srv,
                extras.uav,
                parsed.bindings.len()
            ));
            counter!("native.pipeline.skipped_reflected").inc();
            return Ok(0);
        }
        if !extras.missing_cbv.is_empty() || !extras.missing_sampler.is_empty() {
            // The oracle only logged these (a root CBV address / static sampler must come from
            // the Java binding table); PSO creation will report the mismatch if it matters.
            diag!(
                Level::Warn,
                "[dx12-native] createGraphicsPipeline: shader uses CBV/sampler registers the \
                 binding table does not declare: cbv={:?} sampler={:?}",
                extras.missing_cbv,
                extras.missing_sampler
            );
        }

        let desc = graphics::graphics_pipeline_desc(&parsed, vs_bytecode, ps_bytecode, &extras);
        // Logging the W2 descriptor's rasterizer state (not the parsed fields) is the create
        // line's evidence that `cullEnabled`/`polygonMode` were applied, not just parsed.
        let raster = graphics::rasterizer_summary(desc.rasterizer());
        let Bridge {
            session, pipelines, ..
        } = self;
        let session = session.as_mut().ok_or(BridgeError::NotInitialized)?;
        let Session {
            device,
            roots,
            pipeline_cache,
            ..
        } = session;
        let pipeline = match pipeline_cache.get_or_create(device, &desc, roots) {
            Ok(pipeline) => pipeline,
            Err(error) if is_pipeline_data_error(&error) => {
                return Err(BridgeError::Pipeline {
                    kind: "create graphics pipeline",
                    source: error,
                });
            }
            Err(error) => {
                redstone_diag::log(
                    Level::Error,
                    format!(
                        "[dx12-native] createGraphicsPipeline FAILED topology={} raster={} \
                         rt={} depth={} inputs={} bindings={} vs={}B ps={}B: {error} \
                         (returns 0; the Java frontend skips this pipeline)",
                        graphics::topology_label(parsed.topology),
                        raster,
                        graphics::color_target_summary(&parsed),
                        graphics::depth_summary(&parsed),
                        parsed.vertex_elements.len(),
                        parsed.bindings.len(),
                        desc.vs_bytecode().len(),
                        desc.ps_bytecode().len()
                    ),
                );
                counter!("native.pipeline.create_failed").inc();
                return Ok(0);
            }
        };
        let handle = pipelines.insert(PipelineEntry {
            pipeline: Arc::clone(&pipeline),
        });
        evidence(format!(
            "[dx12-native] createGraphicsPipeline ok handle=0x{handle:016X} pso=0x{:X} \
             withDepth=0x{:X} withoutDepth=0x{:X} distinct={} topo={}({}) raster={} rt={} \
             depth={} inputs={} bindings={} extra_srv={:?} extra_uav={:?} vs={}B ps={}B name=\"{}\"",
            pipeline.pso_identity(parsed.depth.is_some()) as usize,
            pipeline.pso_identity(true) as usize,
            pipeline.pso_identity(false) as usize,
            u8::from(pipeline.without_depth_is_distinct()),
            graphics::topology_label(parsed.topology),
            parsed.topology.ordinal(),
            raster,
            graphics::color_target_summary(&parsed),
            graphics::depth_summary(&parsed),
            parsed.vertex_elements.len(),
            graphics::binding_summary(&parsed.bindings),
            extras.srv,
            extras.uav,
            desc.vs_bytecode().len(),
            desc.ps_bytecode().len(),
            desc.name().unwrap_or("dx12Graphics")
        ));
        counter!("native.pipeline.created").inc();
        Ok(handle)
    }

    /// `dx12SetPipeline`: bind the matching PSO variant, its root signature and the draw state.
    fn set_pipeline(
        &mut self,
        ctx: u64,
        pipeline: u64,
        has_depth: bool,
    ) -> Result<(), BridgeError> {
        let Bridge {
            session,
            encoders,
            objects,
            surfaces,
            pipelines,
            ..
        } = self;
        if session.is_none() {
            return Err(BridgeError::NotInitialized);
        }
        // Resolve both handles before touching the command list, so a stale pipeline does not
        // half-bind a state.
        let entry = pipelines
            .get(pipeline)
            .map_err(|error| pipeline_lookup_error(objects, encoders, surfaces, pipeline, error))?;
        let encoder = require_encoder_mut(encoders, objects, ctx)?;
        encoder
            .context
            .set_pipeline(&entry.pipeline, has_depth)
            .map_err(|source| BridgeError::Command {
                kind: "setPipeline",
                source,
            })?;
        let fast_paths = encoder.context.stats().pipeline_fast_paths;
        diag!(
            Level::Debug,
            "[dx12-native] setPipeline ok ctx=0x{ctx:016X} pipeline=0x{pipeline:016X} pso=0x{:X} \
             hasDepth={} topo={} fastPath={fast_paths}",
            entry.pipeline.pso_identity(has_depth) as usize,
            u8::from(has_depth),
            graphics::topology_label(entry.pipeline.topology())
        );
        Ok(())
    }

    /// `dx12DestroyPipeline`: evict the cache entry and release (or defer) the handle's `Arc`.
    fn destroy_pipeline(&mut self, handle: u64) -> Result<(), BridgeError> {
        let PipelineEntry { pipeline } = self.pipelines.take(handle)?;
        // The Java pipeline object is gone: a later `dx12CreateGraphicsPipeline` with the same
        // `CreateInfo` must build a fresh PSO instead of returning one the caller destroyed.
        let description = Arc::clone(pipeline.description());
        let session = match self.session.as_mut() {
            Some(session) => session,
            None => {
                drop(pipeline);
                return Ok(());
            }
        };
        let evicted = session.pipeline_cache.remove(&description);
        let defer = should_defer_release(
            session.sync.open_lists(),
            session.sync.queue_fence_value(),
            session.device.fence().get_completed(),
        );
        if defer {
            let required_fence = {
                let Session { sync, retire, .. } = session;
                retire.retire(DeferredObject::Pipeline { handle, pipeline }, sync)
            };
            diag!(
                Level::Debug,
                "[dx12-native] destroy deferred pipeline handle=0x{handle:016X} until queue fence \
                 {required_fence} (open lists or GPU work in flight) evicted={evicted}"
            );
            counter!("native.pipeline.destroy_deferred").inc();
            return Ok(());
        }
        // No list can reference the PSO and the GPU is at the queue fence: release now.
        drop(pipeline);
        diag!(
            Level::Debug,
            "[dx12-native] destroy pipeline handle=0x{handle:016X} evicted={evicted}"
        );
        counter!("native.pipeline.destroyed").inc();
        Ok(())
    }

    // -- compute pipelines (P69: LOD / shader-pack GPU compute) --------------

    /// `dx12CreateComputePipeline`: compile `cs_5_1`, build the root signature + PSO + binding
    /// heap, and return a registry handle.
    ///
    /// The ABI returns a `jlong`; every failure is `0` with one `[dx12-native]` error line
    /// (the Javadoc's "0 means failure, the error went to stderr" contract — our stderr is the
    /// diag sink). Compilation runs **before** the session is created, so a bad HLSL cannot
    /// allocate a device as a side effect. The Java callers (`Dx12LodRenderer.ensureCompute`,
    /// `Dx12ShaderPackRenderer.computePipelineFor`) treat `0` as "fall back to CPU / skip pass".
    fn create_compute_pipeline(
        &mut self,
        source: &[u8],
        srv_count: i32,
        uav_count: i32,
        const_count: i32,
    ) -> Result<u64, BridgeError> {
        if source.is_empty() {
            report_compute_create_failure("empty HLSL source");
            return Ok(0);
        }
        if srv_count < 0 || uav_count < 0 {
            report_compute_create_failure(&format!(
                "negative binding count (srv={srv_count} uav={uav_count})"
            ));
            return Ok(0);
        }
        // The oracle clamps a negative constant count to 0 (`dx12_device.cpp:4918`) and
        // `ComputeRootPlan::new` enforces the 64-DWORD budget and the 60-binding cap.
        let const_count = const_count.max(0) as u32;
        let binding_count = (srv_count as u32).saturating_add(uav_count as u32);
        if binding_count > redstone_gpu::ComputeRootPlan::MAX_BINDINGS {
            report_compute_create_failure(&format!(
                "srv={srv_count} + uav={uav_count} exceeds the {} descriptor-range limit",
                redstone_gpu::ComputeRootPlan::MAX_BINDINGS
            ));
            return Ok(0);
        }
        if const_count > redstone_gpu::contracts::ROOT_CONSTANT_DWORD_LIMIT {
            report_compute_create_failure(&format!(
                "constCount={const_count} exceeds the {} DWORD root-constant budget",
                redstone_gpu::contracts::ROOT_CONSTANT_DWORD_LIMIT
            ));
            return Ok(0);
        }
        let bytecode = match graphics::compile_compute(source) {
            Ok(bytecode) => bytecode,
            Err(error) => {
                report_compute_create_failure(&error.to_string());
                counter!("native.compute_pipeline.compile_failed").inc();
                return Ok(0);
            }
        };
        self.ensure_session()?;
        let desc =
            ComputePipelineDesc::new(bytecode, srv_count as u32, uav_count as u32, const_count);
        let Bridge {
            session,
            compute_pipelines,
            ..
        } = self;
        let session = session.as_mut().ok_or(BridgeError::NotInitialized)?;
        let pipeline = match ComputePipeline::create(&session.device, &desc, &mut session.roots) {
            Ok(pipeline) => pipeline,
            Err(error) => {
                report_compute_create_failure(&error.to_string());
                return Ok(0);
            }
        };
        let plan = pipeline.plan();
        // The PSO pointer is diagnostic only; the opaque handle is the stable identity.
        let pso = pipeline.pso_identity() as usize;
        let root_layout = if plan.has_constants() {
            "b0+merged-srv/uav-table"
        } else {
            "merged-srv/uav-table"
        };
        let handle = compute_pipelines.insert(ComputePipelineEntry { pipeline });
        evidence(format!(
            "[dx12-native] createComputePipeline ok handle=0x{handle:016X} pso=0x{pso:X} \
             srv={} uav={} consts={} dxbc={}B heapSlots={} root={root_layout}",
            plan.srv_count(),
            plan.uav_count(),
            plan.const_count(),
            desc.cs_bytecode().len(),
            plan.descriptors_per_slot() * redstone_gpu::COMPUTE_RING_SLOTS
        ));
        counter!("native.compute_pipeline.created").inc();
        Ok(handle)
    }

    /// `dx12DestroyComputePipeline`: release the PSO/root signature/heap, or defer while the GPU
    /// may still reference them (the same drain rule as graphics pipelines and resources).
    fn destroy_compute_pipeline(&mut self, handle: u64) -> Result<(), BridgeError> {
        let ComputePipelineEntry { pipeline } = self.compute_pipelines.take(handle)?;
        let Some(session) = self.session.as_mut() else {
            drop(pipeline);
            return Ok(());
        };
        let defer = should_defer_release(
            session.sync.open_lists(),
            session.sync.queue_fence_value(),
            session.device.fence().get_completed(),
        );
        if defer {
            let required_fence = {
                let Session { sync, retire, .. } = session;
                retire.retire(DeferredObject::ComputePipeline { handle, pipeline }, sync)
            };
            diag!(
                Level::Debug,
                "[dx12-native] destroy compute pipeline deferred handle=0x{handle:016X} until \
                 queue fence {required_fence} (open lists or GPU work in flight)"
            );
            counter!("native.compute_pipeline.destroy_deferred").inc();
            return Ok(());
        }
        drop(pipeline);
        diag!(
            Level::Debug,
            "[dx12-native] destroy compute pipeline handle=0x{handle:016X}"
        );
        counter!("native.compute_pipeline.destroyed").inc();
        Ok(())
    }

    /// `dx12DispatchCompute`: bind the packed SRV/UAV structured-buffer views + root constants
    /// and record one `Dispatch`.
    ///
    /// Returns `Ok(())`, or a diagnostic string for every rejection. The JNI export turns the
    /// string into a Java `String` (null = success) because both callers chain that contract:
    /// `Dx12LodRenderer.dispatchVertexBuild` permanently falls back to CPU on a non-null reason,
    /// and `Dx12ShaderPackRenderer` aborts the frame's pass chain.
    #[allow(clippy::too_many_arguments)]
    fn dispatch_compute(
        &mut self,
        ctx: u64,
        pipeline: u64,
        constants: &[i32],
        srvs: &[ComputeDispatchBinding],
        uavs: &[ComputeDispatchBinding],
        groups: [i32; 3],
    ) -> Result<(), String> {
        let Bridge {
            session,
            encoders,
            objects,
            compute_pipelines,
            compute_dispatch_logged,
            ..
        } = self;
        let session = session
            .as_ref()
            .ok_or_else(|| "the D3D12 session is not initialised".to_owned())?;
        let entry = compute_pipelines
            .get(pipeline)
            .map_err(|error| format!("pipeline handle: {error}"))?;
        let plan = entry.pipeline.plan();
        if srvs.len() as u32 != plan.srv_count() || uavs.len() as u32 != plan.uav_count() {
            return Err(format!(
                "binding count mismatch: srv={} (declared {}), uav={} (declared {})",
                srvs.len(),
                plan.srv_count(),
                uavs.len(),
                plan.uav_count()
            ));
        }
        if constants.len() as u32 > plan.const_count() {
            return Err(format!(
                "constant count mismatch: {} supplied, {} declared",
                constants.len(),
                plan.const_count()
            ));
        }
        let encoder = require_encoder_mut(encoders, objects, ctx)
            .map_err(|error| format!("context handle: {error}"))?;
        let srv_bindings = compute_bindings(objects, srvs, "srv")?;
        let uav_bindings = compute_bindings(objects, uavs, "uav")?;
        let constants_u32: Vec<u32> = constants.iter().map(|value| *value as u32).collect();
        let groups = groups.map(|value| value.max(0) as u32);
        encoder
            .context
            .dispatch_compute(
                &session.device,
                &entry.pipeline,
                &constants_u32,
                &srv_bindings,
                &uav_bindings,
                groups,
            )
            .map_err(|error| error.to_string())?;
        counter!("native.compute_dispatch").inc();
        if !*compute_dispatch_logged {
            *compute_dispatch_logged = true;
            evidence(format!(
                "[dx12-native] dispatchCompute ok ctx=0x{ctx:016X} pipeline=0x{pipeline:016X} \
                 srv={} uav={} consts={} groups={}x{}x{} (first dispatch; every dispatch is a \
                 DEBUG line in the W2 layer)",
                plan.srv_count(),
                plan.uav_count(),
                constants_u32.len(),
                groups[0],
                groups[1],
                groups[2]
            ));
        }
        Ok(())
    }

    // -- command recording -------------------------------------------------

    fn copy_buffer(
        &mut self,
        handle: u64,
        source: u64,
        source_offset: i64,
        destination: u64,
        destination_offset: i64,
        size: i64,
    ) -> Result<(), BridgeError> {
        let source_offset = non_negative_u64("srcOffset", source_offset)?;
        let destination_offset = non_negative_u64("dstOffset", destination_offset)?;
        let size = non_negative_u64("size", size)?;
        let Bridge {
            session,
            encoders,
            objects,
            ..
        } = self;
        let _ = session.as_ref().ok_or(BridgeError::NotInitialized)?;
        let encoder = require_encoder_mut(encoders, objects, handle)?;
        let source = as_buffer(objects.get(source)?, source)?;
        let destination = as_buffer(objects.get(destination)?, destination)?;
        encoder
            .context
            .copy_buffer_to_buffer(source, source_offset, destination, destination_offset, size)
            .map_err(|source| BridgeError::Command {
                kind: "copy buffer",
                source,
            })
    }

    /// `dx12WriteToTexture`: tightly-packed texels from a staging buffer into a sub-region.
    #[allow(clippy::too_many_arguments)]
    fn write_to_texture(
        &mut self,
        handle: u64,
        staging: u64,
        staging_offset: i64,
        width: i32,
        height: i32,
        texture: u64,
        mip: i32,
        layer: i32,
        destination_x: i32,
        destination_y: i32,
    ) -> Result<(), BridgeError> {
        let staging_offset = non_negative_u64("stagingOffset", staging_offset)?;
        let width = non_negative_u32("width", width)?;
        let height = non_negative_u32("height", height)?;
        let mip = non_negative_u32("mip", mip)?;
        let layer = non_negative_u32("layer", layer)?;
        let destination_x = non_negative_u32("dstX", destination_x)?;
        let destination_y = non_negative_u32("dstY", destination_y)?;
        let Bridge {
            session,
            encoders,
            objects,
            ..
        } = self;
        let session = session.as_ref().ok_or(BridgeError::NotInitialized)?;
        let encoder = require_encoder_mut(encoders, objects, handle)?;
        let (staging, texture) = buffer_and_texture_mut(objects, staging, texture)?;
        encoder
            .context
            .copy_buffer_to_texture(
                &session.device,
                staging,
                staging_offset,
                width,
                height,
                texture,
                mip,
                layer,
                destination_x,
                destination_y,
                width,
                height,
            )
            .map_err(|source| BridgeError::Command {
                kind: "write to texture",
                source,
            })
    }

    /// `dx12CopyBufferToTexture`: a (possibly padded) source sub-rect into a texture.
    #[allow(clippy::too_many_arguments)]
    fn copy_buffer_to_texture(
        &mut self,
        handle: u64,
        source: u64,
        source_offset: i64,
        source_width: i32,
        source_height: i32,
        texture: u64,
        mip: i32,
        layer: i32,
        destination_x: i32,
        destination_y: i32,
        width: i32,
        height: i32,
    ) -> Result<(), BridgeError> {
        let source_offset = non_negative_u64("srcOffset", source_offset)?;
        let source_width = non_negative_u32("srcWidth", source_width)?;
        let source_height = non_negative_u32("srcHeight", source_height)?;
        let mip = non_negative_u32("mip", mip)?;
        let layer = non_negative_u32("layer", layer)?;
        let destination_x = non_negative_u32("dstX", destination_x)?;
        let destination_y = non_negative_u32("dstY", destination_y)?;
        let width = non_negative_u32("w", width)?;
        let height = non_negative_u32("h", height)?;
        let Bridge {
            session,
            encoders,
            objects,
            ..
        } = self;
        let session = session.as_ref().ok_or(BridgeError::NotInitialized)?;
        let encoder = require_encoder_mut(encoders, objects, handle)?;
        let (source, texture) = buffer_and_texture_mut(objects, source, texture)?;
        encoder
            .context
            .copy_buffer_to_texture(
                &session.device,
                source,
                source_offset,
                source_width,
                source_height,
                texture,
                mip,
                layer,
                destination_x,
                destination_y,
                width,
                height,
            )
            .map_err(|source| BridgeError::Command {
                kind: "copy buffer to texture",
                source,
            })
    }

    /// `dx12CopyTextureToBuffer`: a texture sub-rect into a compact readback buffer.
    #[allow(clippy::too_many_arguments)]
    fn copy_texture_to_buffer(
        &mut self,
        handle: u64,
        texture: u64,
        mip: i32,
        layer: i32,
        source_x: i32,
        source_y: i32,
        width: i32,
        height: i32,
        destination: u64,
        destination_offset: i64,
    ) -> Result<(), BridgeError> {
        let mip = non_negative_u32("mip", mip)?;
        let layer = non_negative_u32("layer", layer)?;
        let source_x = non_negative_u32("srcX", source_x)?;
        let source_y = non_negative_u32("srcY", source_y)?;
        let width = non_negative_u32("w", width)?;
        let height = non_negative_u32("h", height)?;
        let destination_offset = non_negative_u64("dstOffset", destination_offset)?;
        let Bridge {
            session,
            encoders,
            objects,
            ..
        } = self;
        let _ = session.as_ref().ok_or(BridgeError::NotInitialized)?;
        let encoder = require_encoder_mut(encoders, objects, handle)?;
        let texture = as_texture(objects.get(texture)?, texture)?;
        let destination = as_buffer(objects.get(destination)?, destination)?;
        encoder
            .context
            .copy_texture_to_buffer(
                texture,
                mip,
                layer,
                source_x,
                source_y,
                width,
                height,
                destination,
                destination_offset,
            )
            .map_err(|source| BridgeError::Command {
                kind: "copy texture to buffer",
                source,
            })
    }

    /// `dx12CopyTextureToTexture`: same-format sub-rect copy.
    #[allow(clippy::too_many_arguments)]
    fn copy_texture_to_texture(
        &mut self,
        handle: u64,
        source: u64,
        destination: u64,
        mip: i32,
        layer: i32,
        source_x: i32,
        source_y: i32,
        destination_x: i32,
        destination_y: i32,
        width: i32,
        height: i32,
    ) -> Result<(), BridgeError> {
        let mip = non_negative_u32("mip", mip)?;
        let layer = non_negative_u32("layer", layer)?;
        let source_x = non_negative_u32("srcX", source_x)?;
        let source_y = non_negative_u32("srcY", source_y)?;
        let destination_x = non_negative_u32("dstX", destination_x)?;
        let destination_y = non_negative_u32("dstY", destination_y)?;
        let width = non_negative_u32("w", width)?;
        let height = non_negative_u32("h", height)?;
        let Bridge {
            session,
            encoders,
            objects,
            ..
        } = self;
        let _ = session.as_ref().ok_or(BridgeError::NotInitialized)?;
        let encoder = require_encoder_mut(encoders, objects, handle)?;
        let source = as_texture(objects.get(source)?, source)?;
        let destination = as_texture(objects.get(destination)?, destination)?;
        encoder
            .context
            .copy_texture_to_texture(
                source,
                destination,
                mip,
                layer,
                source_x,
                source_y,
                destination_x,
                destination_y,
                width,
                height,
            )
            .map_err(|source| BridgeError::Command {
                kind: "copy texture to texture",
                source,
            })
    }

    // -- render passes -----------------------------------------------------

    /// `dx12BeginRenderPass`: resolve attachments, bind them, clear, set the viewport/scissor.
    ///
    /// The ABI carries one rect for both the viewport and the scissor, but 26.4's render-pass
    /// contract (and W2's [`redstone_gpu::cmd::PassViewport`]) is **viewport = the full
    /// attachment, scissor = the render area**. `Java` therefore hands the full attachment here
    /// and re-applies a sub-rectangle through `dx12SetScissor`
    /// (`Dx12CommandEncoderBackend.createRenderPass`); [`render_area_for`] reproduces that, so a
    /// pass never gets a smaller viewport than the attachment (the GuiItemAtlas 48 px icon bug).
    #[allow(clippy::too_many_arguments)]
    fn begin_render_pass(
        &mut self,
        handle: u64,
        colors: &[ColorPassRequest],
        depth: Option<DepthPassRequest>,
        area: [i32; 4],
    ) -> Result<(), BridgeError> {
        let Bridge {
            session,
            encoders,
            objects,
            ..
        } = self;
        let session = session.as_ref().ok_or(BridgeError::NotInitialized)?;
        let encoder = require_encoder_mut(encoders, objects, handle)?;

        let mut attachments: Vec<ColorAttachment<'_>> = Vec::with_capacity(colors.len());
        for request in colors {
            if request.texture == 0 {
                continue;
            }
            let texture = as_texture(objects.get(request.texture)?, request.texture)?;
            let mut attachment = ColorAttachment::new(texture).with_mip(request.mip);
            if let Some(clear) = request.clear {
                attachment = attachment.with_clear(clear);
            }
            attachments.push(attachment);
        }
        let depth_attachment = match depth {
            Some(request) if request.texture != 0 => {
                let texture = as_texture(objects.get(request.texture)?, request.texture)?;
                let mut attachment = DepthAttachment::new(texture).with_mip(request.mip);
                if let Some(value) = request.clear {
                    // LOAD (`None`) keeps the reverse-Z pre-clear: vanilla clears depth to 0.0
                    // *before* the main pass, and a pass-time clear to 1.0 discarded every
                    // GREATER_EQUAL fragment (the black-screen incident, `dx12_device.cpp:3651`).
                    attachment = attachment.with_clear(ClearHint::Depth {
                        depth: value,
                        stencil: 0,
                    });
                }
                Some(attachment)
            }
            _ => None,
        };
        let attachment_size = attachments
            .first()
            .map(|attachment| {
                (
                    attachment.texture.width(),
                    attachment.texture.height(),
                    attachment.mip,
                )
            })
            .or_else(|| {
                depth_attachment.as_ref().map(|attachment| {
                    (
                        attachment.texture.width(),
                        attachment.texture.height(),
                        attachment.mip,
                    )
                })
            })
            .map(|(width, height, mip)| {
                // A mip-level attachment (the 26.4 per-level atlas upload, `colorMips[i]`) sizes
                // the pass from its own level; the base size made the viewport 2^mip too large
                // and the mip kept only the top-left quarter of each sprite.
                redstone_gpu::contracts::AttachmentSize::for_mip_level(width, height, mip)
            })
            .transpose()
            .map_err(|source| BridgeError::Contract {
                kind: "dx12BeginRenderPass attachment size",
                source,
            })?
            .ok_or_else(|| BridgeError::Argument {
                message: "dx12BeginRenderPass: no usable attachment (every colour handle is 0 and \
                          depthTexture is 0)"
                    .to_owned(),
            })?;
        let attachment_size = (attachment_size.width(), attachment_size.height());
        let has_depth = depth_attachment.is_some();
        let render_area = render_area_for(area, attachment_size);
        let viewport = encoder
            .context
            .begin_render_pass(&session.device, &attachments, depth_attachment, render_area)
            .map_err(|source| BridgeError::Command {
                kind: "beginRenderPass",
                source,
            })?;
        let scissor = viewport.scissor();
        diag!(
            Level::Debug,
            "[dx12-native] beginRenderPass ok ctx=0x{handle:016X} colors={} depth={} \
             attachment={}x{} viewport=0,0 {}x{} scissor={},{} {}x{} (viewport is always the full \
             attachment)",
            attachments.len(),
            if has_depth { "yes" } else { "none" },
            attachment_size.0,
            attachment_size.1,
            attachment_size.0,
            attachment_size.1,
            scissor.x(),
            scissor.y(),
            scissor.width(),
            scissor.height()
        );
        counter!("native.render_pass.begun").inc();
        first_render_pass_evidence(handle, attachments.len(), attachment_size, scissor);
        Ok(())
    }

    /// `dx12EndRenderPass`: restore every attachment to `COMMON` (idempotent, like the oracle).
    fn end_render_pass(&mut self, handle: u64) -> Result<(), BridgeError> {
        let Bridge {
            encoders, objects, ..
        } = self;
        let encoder = require_encoder_mut(encoders, objects, handle)?;
        encoder
            .context
            .end_render_pass()
            .map_err(|source| BridgeError::Command {
                kind: "endRenderPass",
                source,
            })?;
        diag!(
            Level::Debug,
            "[dx12-native] endRenderPass ok ctx=0x{handle:016X}"
        );
        counter!("native.render_pass.ended").inc();
        Ok(())
    }

    // -- clears ------------------------------------------------------------

    /// `dx12ClearColorTexture`: a full-attachment colour clear.
    fn clear_color_texture(
        &mut self,
        handle: u64,
        texture: u64,
        color: [f32; 4],
    ) -> Result<(), BridgeError> {
        let Bridge {
            session,
            encoders,
            objects,
            ..
        } = self;
        let session = session.as_ref().ok_or(BridgeError::NotInitialized)?;
        let encoder = require_encoder_mut(encoders, objects, handle)?;
        let texture_handle = texture;
        let texture = as_texture(objects.get(texture_handle)?, texture_handle)?;
        encoder
            .context
            .clear_color(&session.device, texture, color)
            .map_err(|source| BridgeError::Command {
                kind: "clearColorTexture",
                source,
            })?;
        diag!(
            Level::Debug,
            "[dx12-native] clearColorTexture ok ctx=0x{handle:016X} texture=0x{texture_handle:016X} \
             rgba=({}, {}, {}, {})",
            color[0],
            color[1],
            color[2],
            color[3]
        );
        counter!("native.clear.color").inc();
        Ok(())
    }

    /// `dx12ClearColorTextureRegion`: the GuiItemAtlas stale-slot path (one rectangle only).
    #[allow(clippy::too_many_arguments)]
    fn clear_color_texture_region(
        &mut self,
        handle: u64,
        texture: u64,
        color: [f32; 4],
        rect: [i32; 4],
    ) -> Result<(), BridgeError> {
        let Some(rect) = clear_region(rect, "dx12ClearColorTextureRegion")? else {
            // The oracle returned `true` without recording anything for an empty region.
            return Ok(());
        };
        let Bridge {
            session,
            encoders,
            objects,
            ..
        } = self;
        let session = session.as_ref().ok_or(BridgeError::NotInitialized)?;
        let encoder = require_encoder_mut(encoders, objects, handle)?;
        let texture_handle = texture;
        let texture = as_texture(objects.get(texture_handle)?, texture_handle)?;
        encoder
            .context
            .clear_color_region(&session.device, texture, color, rect)
            .map_err(|source| BridgeError::Command {
                kind: "clearColorTextureRegion",
                source,
            })?;
        diag!(
            Level::Debug,
            "[dx12-native] clearColorTextureRegion ok ctx=0x{handle:016X} \
             texture=0x{texture_handle:016X} \
             rect={},{} {}x{} rgba=({}, {}, {}, {})",
            rect.x(),
            rect.y(),
            rect.width(),
            rect.height(),
            color[0],
            color[1],
            color[2],
            color[3]
        );
        counter!("native.clear.color_region").inc();
        Ok(())
    }

    /// `dx12ClearDepthTexture`: a full-attachment depth clear.
    fn clear_depth_texture(
        &mut self,
        handle: u64,
        texture: u64,
        depth: f64,
    ) -> Result<(), BridgeError> {
        let hint = ClearHint::Depth {
            depth: depth as f32,
            stencil: 0,
        };
        let Bridge {
            session,
            encoders,
            objects,
            ..
        } = self;
        let session = session.as_ref().ok_or(BridgeError::NotInitialized)?;
        let encoder = require_encoder_mut(encoders, objects, handle)?;
        let texture_handle = texture;
        let texture = as_texture(objects.get(texture_handle)?, texture_handle)?;
        encoder
            .context
            .clear_depth(&session.device, texture, hint)
            .map_err(|source| BridgeError::Command {
                kind: "clearDepthTexture",
                source,
            })?;
        diag!(
            Level::Debug,
            "[dx12-native] clearDepthTexture ok ctx=0x{handle:016X} texture=0x{texture_handle:016X} \
             depth={:.6}",
            depth as f32
        );
        counter!("native.clear.depth").inc();
        Ok(())
    }

    /// `dx12ClearDepthTextureRegion`: one rectangle of a depth texture.
    fn clear_depth_texture_region(
        &mut self,
        handle: u64,
        texture: u64,
        depth: f64,
        rect: [i32; 4],
    ) -> Result<(), BridgeError> {
        let Some(rect) = clear_region(rect, "dx12ClearDepthTextureRegion")? else {
            return Ok(());
        };
        let hint = ClearHint::Depth {
            depth: depth as f32,
            stencil: 0,
        };
        let Bridge {
            session,
            encoders,
            objects,
            ..
        } = self;
        let session = session.as_ref().ok_or(BridgeError::NotInitialized)?;
        let encoder = require_encoder_mut(encoders, objects, handle)?;
        let texture_handle = texture;
        let texture = as_texture(objects.get(texture_handle)?, texture_handle)?;
        encoder
            .context
            .clear_depth_region(&session.device, texture, hint, rect)
            .map_err(|source| BridgeError::Command {
                kind: "clearDepthTextureRegion",
                source,
            })?;
        diag!(
            Level::Debug,
            "[dx12-native] clearDepthTextureRegion ok ctx=0x{handle:016X} \
             texture=0x{texture_handle:016X} rect={},{} {}x{} depth={:.6}",
            rect.x(),
            rect.y(),
            rect.width(),
            rect.height(),
            depth as f32
        );
        counter!("native.clear.depth_region").inc();
        Ok(())
    }

    // -- draw state --------------------------------------------------------

    /// `dx12SetScissor`: replace the pass scissor without touching the viewport.
    fn set_scissor(&mut self, handle: u64, area: [i32; 4]) -> Result<(), BridgeError> {
        let Bridge {
            encoders, objects, ..
        } = self;
        let encoder = require_encoder_mut(encoders, objects, handle)?;
        match scissor_from_java(area) {
            Some(rect) => {
                encoder
                    .context
                    .set_scissor(rect)
                    .map_err(|source| BridgeError::Command {
                        kind: "setScissor",
                        source,
                    })?;
                diag!(
                    Level::Debug,
                    "[dx12-native] setScissor ok ctx=0x{handle:016X} rect={},{} {}x{}",
                    rect.x(),
                    rect.y(),
                    rect.width(),
                    rect.height()
                );
                counter!("native.scissor.set").inc();
                Ok(())
            }
            None => {
                // A degenerate rect clips everything in D3D12; W2's `ScissorRect` cannot express
                // an empty rectangle, so the call is skipped (the previous scissor stays). This
                // is a documented W2 gap (`JNI-BRIDGE.md` §7.2 gap 7) and cannot happen for a
                // GUI region with a positive size.
                note_empty_scissor(area);
                Ok(())
            }
        }
    }

    /// `dx12SetVertexBuffer`: bind a vertex-buffer view.
    ///
    /// The ABI carries a `stride` (Java's `getVertexSize()`), but W2 deliberately ignores it and
    /// derives the stride from the bound pipeline's input layout — that override *is* the P25 fix
    /// (`PIPELINE.md` §3). The argument is only logged and checked for consistency.
    fn set_vertex_buffer(
        &mut self,
        handle: u64,
        slot: i32,
        buffer: u64,
        offset: i64,
        stride: i32,
    ) -> Result<(), BridgeError> {
        if slot < 0 || slot as u32 >= graphics::MAX_VERTEX_SLOTS {
            return Err(BridgeError::Argument {
                message: format!(
                    "dx12SetVertexBuffer: slot {slot} is outside 0..{}",
                    graphics::MAX_VERTEX_SLOTS - 1
                ),
            });
        }
        let offset = non_negative_u64("offset", offset)?;
        let Bridge {
            encoders, objects, ..
        } = self;
        let encoder = require_encoder_mut(encoders, objects, handle)?;
        let buffer_handle = buffer;
        let buffer = as_buffer(objects.get(buffer_handle)?, buffer_handle)?;
        encoder
            .context
            .set_vertex_buffer(slot as u32, buffer, offset)
            .map_err(|source| BridgeError::Command {
                kind: "setVertexBuffer",
                source,
            })?;
        diag!(
            Level::Debug,
            "[dx12-native] setVertexBuffer ok ctx=0x{handle:016X} slot={slot} \
             buffer=0x{buffer_handle:016X} offset={offset} javaStride={stride} \
             (W2 binds the pipeline-derived stride)"
        );
        counter!("native.vertex_buffer.set").inc();
        Ok(())
    }

    /// `dx12SetIndexBuffer`: `indexType` 0 = `R16_UINT`, 1 = `R32_UINT`.
    fn set_index_buffer(
        &mut self,
        handle: u64,
        buffer: u64,
        index_type: i32,
    ) -> Result<(), BridgeError> {
        let index32 = match index_type {
            0 => false,
            1 => true,
            other => {
                return Err(BridgeError::Argument {
                    message: format!(
                        "dx12SetIndexBuffer: indexType {other} is neither 0 (R16_UINT) nor \
                         1 (R32_UINT)"
                    ),
                });
            }
        };
        let Bridge {
            encoders, objects, ..
        } = self;
        let encoder = require_encoder_mut(encoders, objects, handle)?;
        let buffer_handle = buffer;
        let buffer = as_buffer(objects.get(buffer_handle)?, buffer_handle)?;
        encoder
            .context
            .set_index_buffer(buffer, index32)
            .map_err(|source| BridgeError::Command {
                kind: "setIndexBuffer",
                source,
            })?;
        diag!(
            Level::Debug,
            "[dx12-native] setIndexBuffer ok ctx=0x{handle:016X} buffer=0x{buffer_handle:016X} \
             format={}",
            if index32 { "R32_UINT" } else { "R16_UINT" }
        );
        counter!("native.index_buffer.set").inc();
        Ok(())
    }

    /// `dx12PushDescriptors`: write this draw's descriptors into the session ring and bind tables.
    ///
    /// The binding list must be the pipeline's declared table in the same order; W2 enforces that
    /// (count and class per index) and writes the reflected NULL tail in lockstep with the root
    /// signature ranges (`PIPELINE.md` §5). The oracle silently bound the wrong slot, which is
    /// the class of bug this wave must not reproduce.
    fn push_descriptors(
        &mut self,
        handle: u64,
        requests: &[PushBindingRequest],
    ) -> Result<(), BridgeError> {
        let Bridge {
            session,
            encoders,
            objects,
            ..
        } = self;
        let session = session.as_ref().ok_or(BridgeError::NotInitialized)?;
        let encoder = require_encoder_mut(encoders, objects, handle)?;
        let mut bindings: Vec<DrawBinding<'_>> = Vec::with_capacity(requests.len());
        for request in requests {
            match request.kind {
                PushBindingKind::ConstantBuffer => {
                    let buffer = as_buffer(objects.get(request.buffer)?, request.buffer)?;
                    // A CBV is a root descriptor: the GPU address is baked into the list and the
                    // recorded length is not part of the D3D12 view (the oracle did the same).
                    bindings.push(DrawBinding::ConstantBuffer {
                        buffer,
                        offset: request.offset,
                    });
                }
                PushBindingKind::Texture => {
                    let (view, texture) = match objects.get(request.view)? {
                        Object::TextureView { view, texture } => (view, *texture),
                        other => {
                            return Err(BridgeError::WrongKind {
                                handle: request.view,
                                expected: "texture view",
                                actual: other.kind(),
                            });
                        }
                    };
                    let texture = as_texture(objects.get(texture)?, texture)?;
                    bindings.push(DrawBinding::Texture { texture, view });
                }
                PushBindingKind::TexelBuffer => {
                    let buffer = as_buffer(objects.get(request.buffer)?, request.buffer)?;
                    let format = GpuFormat::from_java(request.texel_format).map_err(|source| {
                        BridgeError::Resource {
                            kind: "pushDescriptors texel-buffer format",
                            source,
                        }
                    })?;
                    bindings.push(DrawBinding::TexelBuffer {
                        buffer,
                        offset: request.offset,
                        length: request.length,
                        format,
                    });
                }
                PushBindingKind::StructuredBuffer => {
                    let buffer = as_buffer(objects.get(request.buffer)?, request.buffer)?;
                    bindings.push(DrawBinding::StructuredBuffer {
                        buffer,
                        offset: request.offset,
                        length: request.length,
                        stride: push_stride(request.texel_format)?,
                    });
                }
                PushBindingKind::StorageBuffer => {
                    let buffer = as_buffer(objects.get(request.buffer)?, request.buffer)?;
                    bindings.push(DrawBinding::StorageBuffer {
                        buffer,
                        offset: request.offset,
                        length: request.length,
                        stride: push_stride(request.texel_format)?,
                    });
                }
            }
        }
        encoder
            .context
            .push_descriptors(&session.device, &bindings)
            .map_err(|source| BridgeError::Command {
                kind: "pushDescriptors",
                source,
            })?;
        // The three binding-class counts are diagnostic-only; formatting their arguments before
        // `diag!` filters the level made every push scan the request list three times even when
        // DEBUG is off (the shipped default). Compute them only when the line will be emitted.
        if redstone_diag::enabled(Level::Debug) {
            let stats = encoder.context.stats();
            diag!(
                Level::Debug,
                "[dx12-native] pushDescriptors ok ctx=0x{handle:016X} bindings={} cbv={} srv={} \
                 uav={} descriptors_written={}",
                bindings.len(),
                requests
                    .iter()
                    .filter(|request| request.kind == PushBindingKind::ConstantBuffer)
                    .count(),
                requests
                    .iter()
                    .filter(|request| {
                        matches!(
                            request.kind,
                            PushBindingKind::Texture
                                | PushBindingKind::TexelBuffer
                                | PushBindingKind::StructuredBuffer
                        )
                    })
                    .count(),
                requests
                    .iter()
                    .filter(|request| request.kind == PushBindingKind::StorageBuffer)
                    .count(),
                stats.descriptors_written
            );
        }
        counter!("native.push_descriptors").inc();
        first_push_evidence(handle, bindings.len(), requests);
        Ok(())
    }

    // -- draws -------------------------------------------------------------

    /// `dx12Draw`: `DrawInstanced` on the open render pass.
    fn draw(
        &mut self,
        handle: u64,
        vertex_count: i32,
        instance_count: i32,
        first_vertex: i32,
        first_instance: i32,
    ) -> Result<(), BridgeError> {
        let vertex_count = non_negative_u32("vertexCount", vertex_count)?;
        let instance_count = non_negative_u32("instanceCount", instance_count)?;
        let first_vertex = non_negative_u32("firstVertex", first_vertex)?;
        let first_instance = non_negative_u32("firstInstance", first_instance)?;
        let Bridge {
            encoders, objects, ..
        } = self;
        let encoder = require_encoder_mut(encoders, objects, handle)?;
        encoder
            .context
            .draw_instanced(vertex_count, instance_count, first_vertex, first_instance)
            .map_err(|source| BridgeError::Command {
                kind: "draw",
                source,
            })?;
        diag!(
            Level::Debug,
            "[dx12-native] draw ok ctx=0x{handle:016X} vertices={vertex_count} \
             instances={instance_count} first={first_vertex} firstInstance={first_instance}"
        );
        counter!("native.draw").inc();
        first_draw_evidence(handle, "draw", vertex_count as u64);
        Ok(())
    }

    /// `dx12DrawIndexed`: `DrawIndexedInstanced` on the open render pass.
    fn draw_indexed(
        &mut self,
        handle: u64,
        index_count: i32,
        instance_count: i32,
        first_index: i32,
        base_vertex: i32,
        first_instance: i32,
    ) -> Result<(), BridgeError> {
        let index_count = non_negative_u32("indexCount", index_count)?;
        let instance_count = non_negative_u32("instanceCount", instance_count)?;
        let first_index = non_negative_u32("firstIndex", first_index)?;
        let first_instance = non_negative_u32("firstInstance", first_instance)?;
        let Bridge {
            encoders, objects, ..
        } = self;
        let encoder = require_encoder_mut(encoders, objects, handle)?;
        encoder
            .context
            .draw_indexed_instanced(
                index_count,
                instance_count,
                first_index,
                base_vertex,
                first_instance,
            )
            .map_err(|source| BridgeError::Command {
                kind: "drawIndexed",
                source,
            })?;
        diag!(
            Level::Debug,
            "[dx12-native] drawIndexed ok ctx=0x{handle:016X} indices={index_count} \
             instances={instance_count} first={first_index} baseVertex={base_vertex} \
             firstInstance={first_instance}"
        );
        counter!("native.draw_indexed").inc();
        first_draw_evidence(handle, "drawIndexed", index_count as u64);
        Ok(())
    }

    /// `dx12DrawIndexedBatch`: replay `count` indexed draws in one native call, optionally
    /// setting one root CBV before each record.
    ///
    /// The caller pushed the non-varying descriptors and bound the pipeline/vertex/index state
    /// first; this method only sets the varying root CBV (the terrain {@code ChunkSection}) and
    /// records the draws. It never changes the PSO, descriptor tables or vertex/index buffers,
    /// so the serial path's state is preserved exactly.
    #[allow(clippy::too_many_arguments)]
    fn draw_indexed_batch(
        &mut self,
        handle: u64,
        count: i32,
        cbv_index: i32,
        cbv_buffers: &[i64],
        cbv_offsets: &[i64],
        index_counts: &[i32],
        first_indices: &[i32],
        base_vertices: &[i32],
        instance_count: i32,
        first_instance: i32,
    ) -> Result<(), BridgeError> {
        let count = usize::try_from(count).map_err(|_| BridgeError::Argument {
            message: format!("drawIndexedBatch count {count} is negative"),
        })?;
        let instance_count = non_negative_u32("instanceCount", instance_count)?;
        let first_instance = non_negative_u32("firstInstance", first_instance)?;
        if count == 0 {
            return Ok(());
        }
        if index_counts.len() < count || first_indices.len() < count || base_vertices.len() < count
        {
            return Err(BridgeError::Argument {
                message: format!(
                    "drawIndexedBatch arrays are short: count={count} idxCount={} firstIdx={} \
                     baseVert={}",
                    index_counts.len(),
                    first_indices.len(),
                    base_vertices.len()
                ),
            });
        }
        let cbv = match cbv_index {
            -1 => None,
            index if index >= 0 => {
                Some(u32::try_from(index).map_err(|_| BridgeError::Argument {
                    message: format!("drawIndexedBatch cbvIndex {index} overflows u32"),
                })?)
            }
            other => {
                return Err(BridgeError::Argument {
                    message: format!("drawIndexedBatch cbvIndex {other} is below -1"),
                });
            }
        };
        if cbv.is_some() && (cbv_buffers.len() < count || cbv_offsets.len() < count) {
            return Err(BridgeError::Argument {
                message: format!(
                    "drawIndexedBatch short CBV arrays: count={count} buffers={} offsets={}",
                    cbv_buffers.len(),
                    cbv_offsets.len()
                ),
            });
        }
        let Bridge {
            encoders, objects, ..
        } = self;
        // Resolve the per-draw CBV addresses and validate the draw arguments before borrowing
        // the mutable encoder. A short or negative entry is a typed rejection, never a panic.
        let mut addresses = Vec::with_capacity(count);
        let mut counts = Vec::with_capacity(count);
        let mut firsts = Vec::with_capacity(count);
        let mut bases = Vec::with_capacity(count);
        for index in 0..count {
            if cbv.is_some() {
                let offset =
                    u64::try_from(cbv_offsets[index]).map_err(|_| BridgeError::Argument {
                        message: format!(
                            "drawIndexedBatch cbvOffsets[{index}]={} is negative",
                            cbv_offsets[index]
                        ),
                    })?;
                let buffer = buffer_object(
                    objects,
                    cbv_buffers[index] as u64,
                    "dx12DrawIndexedBatch CBV",
                )?;
                let address = buffer.gpu_virtual_address().checked_add(offset).ok_or_else(|| {
                    BridgeError::Argument {
                        message: format!(
                            "drawIndexedBatch cbvBuffers[{index}] + cbvOffsets[{index}] overflows u64"
                        ),
                    }
                })?;
                addresses.push(address);
            }
            let index_count =
                u32::try_from(index_counts[index]).map_err(|_| BridgeError::Argument {
                    message: format!(
                        "drawIndexedBatch indexCounts[{index}]={} is negative",
                        index_counts[index]
                    ),
                })?;
            let first_index =
                u32::try_from(first_indices[index]).map_err(|_| BridgeError::Argument {
                    message: format!(
                        "drawIndexedBatch firstIndices[{index}]={} is negative",
                        first_indices[index]
                    ),
                })?;
            counts.push(index_count);
            firsts.push(first_index);
            bases.push(base_vertices[index]);
        }
        let encoder = require_encoder_mut(encoders, objects, handle)?;
        // A root CBV must be readable as VERTEX_AND_CONSTANT_BUFFER. The serial path does this
        // per push; the batch has one buffer, usually the same ring with different offsets, so
        // the tracker collapses the repeats to a no-op.
        if cbv.is_some() {
            for handle in cbv_buffers.iter().take(count) {
                let buffer = buffer_object(objects, *handle as u64, "dx12DrawIndexedBatch CBV")?;
                encoder
                    .context
                    .transition_buffer(buffer, ResourceUse::VertexOrConstant)
                    .map_err(|source| BridgeError::Command {
                        kind: "drawIndexedBatch",
                        source,
                    })?;
            }
        }
        encoder
            .context
            .draw_indexed_batch(
                cbv,
                &addresses,
                &counts,
                &firsts,
                &bases,
                instance_count,
                first_instance,
            )
            .map_err(|source| BridgeError::Command {
                kind: "drawIndexedBatch",
                source,
            })?;
        diag!(
            Level::Debug,
            "[dx12-native] drawIndexedBatch ok ctx=0x{handle:016X} draws={count} \
             cbvIndex={cbv_index} instances={instance_count} firstInstance={first_instance}"
        );
        counter!("native.draw_indexed_batch").inc();
        first_draw_evidence(handle, "drawIndexedBatch", count as u64);
        Ok(())
    }

    // -- indirect draws ----------------------------------------------------

    /// `dx12DrawIndexedIndirect`: `ExecuteIndirect(DRAW_INDEXED)` on the open render pass.
    fn draw_indexed_indirect(
        &mut self,
        handle: u64,
        commands: u64,
        offset: i64,
        draw_count: i32,
    ) -> Result<(), BridgeError> {
        let offset = non_negative_u64("offset", offset)?;
        let draw_count = non_negative_u32("drawCount", draw_count)?;
        self.record_indexed_indirect(
            handle,
            commands,
            offset,
            draw_count,
            None,
            "drawIndexedIndirect",
        )
    }

    /// `dx12DrawIndexedIndirectCount`: `ExecuteIndirect` with a GPU-side draw count.
    ///
    /// The orphan export (no Java declaration) now records the real D3D12 call: the argument
    /// buffer and the `UINT` count buffer are both transitioned to `INDIRECT_ARGUMENT` by the
    /// command layer, exactly like the frozen C++ (`dx12_device.cpp:5732-5753`).
    fn draw_indexed_indirect_count(
        &mut self,
        handle: u64,
        commands: u64,
        offset: i64,
        count_buffer: u64,
        count_offset: i64,
        max_command_count: i32,
    ) -> Result<(), BridgeError> {
        let offset = non_negative_u64("offset", offset)?;
        let count_offset = non_negative_u64("countOffset", count_offset)?;
        let max_command_count = non_negative_u32("maxCommandCount", max_command_count)?;
        self.record_indexed_indirect(
            handle,
            commands,
            offset,
            max_command_count,
            Some((count_buffer, count_offset)),
            "drawIndexedIndirectCount",
        )
    }

    /// `dx12DrawIndirect`: `ExecuteIndirect(DRAW)` on the open render pass.
    fn draw_indirect(
        &mut self,
        handle: u64,
        commands: u64,
        offset: i64,
        draw_count: i32,
    ) -> Result<(), BridgeError> {
        let offset = non_negative_u64("offset", offset)?;
        let draw_count = non_negative_u32("drawCount", draw_count)?;
        let Bridge {
            session,
            encoders,
            objects,
            ..
        } = self;
        let session = session.as_ref().ok_or(BridgeError::NotInitialized)?;
        let buffer = as_buffer(objects.get(commands)?, commands)?;
        let encoder = require_encoder_mut(encoders, objects, handle)?;
        encoder
            .context
            .draw_indirect(&session.device, buffer, offset, draw_count)
            .map_err(|source| BridgeError::Command {
                kind: "drawIndirect",
                source,
            })?;
        let stats = encoder.context.stats();
        diag!(
            Level::Debug,
            "[dx12-native] drawIndirect ok ctx=0x{handle:016X} draws={draw_count} \
             offset={offset} stride={} indirect_total={}",
            redstone_gpu::DRAW_ARGUMENT_STRIDE,
            stats.indirect_draws
        );
        counter!("native.draw_indirect").inc();
        first_draw_evidence(handle, "drawIndirect", u64::from(draw_count));
        Ok(())
    }

    /// Shared body of the indexed indirect exports.
    fn record_indexed_indirect(
        &mut self,
        handle: u64,
        commands: u64,
        offset: u64,
        max_command_count: u32,
        count: Option<(u64, u64)>,
        op: &'static str,
    ) -> Result<(), BridgeError> {
        let Bridge {
            session,
            encoders,
            objects,
            ..
        } = self;
        let session = session.as_ref().ok_or(BridgeError::NotInitialized)?;
        let buffer = as_buffer(objects.get(commands)?, commands)?;
        let encoder = require_encoder_mut(encoders, objects, handle)?;
        let result = match count {
            None => encoder.context.draw_indexed_indirect(
                &session.device,
                buffer,
                offset,
                max_command_count,
            ),
            Some((count_handle, count_offset)) => {
                let count_buffer = as_buffer(objects.get(count_handle)?, count_handle)?;
                encoder.context.draw_indexed_indirect_count(
                    &session.device,
                    buffer,
                    offset,
                    count_buffer,
                    count_offset,
                    max_command_count,
                )
            }
        };
        result.map_err(|source| BridgeError::Command { kind: op, source })?;
        let stats = encoder.context.stats();
        diag!(
            Level::Debug,
            "[dx12-native] {op} ok ctx=0x{handle:016X} draws={max_command_count} \
             offset={offset} stride={} count_buffer={} indirect_total={}",
            redstone_gpu::DRAW_INDEXED_ARGUMENT_STRIDE,
            if count.is_some() { "yes" } else { "none" },
            stats.indirect_draws
        );
        if op == "drawIndexedIndirect" {
            counter!("native.draw_indexed_indirect").inc();
        } else {
            counter!("native.draw_indexed_indirect_count").inc();
        }
        first_draw_evidence(handle, op, u64::from(max_command_count));
        Ok(())
    }

    // -- HUD overlay -------------------------------------------------------

    /// `dx12SetHudOverlay`: store (or clear) the native-resolution GUI colour target.
    ///
    /// Java pushes this immediately before every `dx12BlitSurface`
    /// (`Dx12HudTarget.pushOverlay`) and pushes `0` once when the feature turns off or the GUI
    /// target fails. Nothing is recorded here: the value is state the next blit composites
    /// (`Session::compose_hud_overlay`), exactly like the oracle's `gHudTex`/`gHudW`/`gHudH`.
    ///
    /// Fail-soft like the oracle, but stricter about lifetime: the push is validated against the
    /// generation-checked registry now, so a stale/wrong-kind handle disables the overlay instead
    /// of failing inside the recorded frame (the oracle's raw pointer would be UB). The export is
    /// `void` and its Java caller does not catch, so this function never reports a failure.
    fn set_hud_overlay(&mut self, texture: u64, width: i32, height: i32) {
        let size = (clamp_hud_extent(width), clamp_hud_extent(height));
        if texture == 0 {
            if let Some(session) = self.session.as_mut() {
                if session.hud.clear() {
                    evidence("[dx12-hud] overlay disabled (tex=0): post-upscale composite off");
                }
            }
            return;
        }
        // Validate before storing: `as_texture` performs the kind check, `objects.get` the
        // generation check. Both borrow the registry only for the call.
        let invalid = match self.objects.get(texture) {
            Ok(object) => as_texture(object, texture)
                .err()
                .map(|error| error.to_string()),
            Err(error) => Some(error.to_string()),
        };
        let Some(session) = self.session.as_mut() else {
            // No device yet: the push is dropped rather than creating a session from a
            // per-frame state call. Java re-pushes every frame, so the next one after
            // `dx12CreateDevice` lands.
            static WARNED: AtomicBool = AtomicBool::new(false);
            if !WARNED.swap(true, Ordering::Relaxed) {
                diag!(
                    Level::Debug,
                    "[dx12-hud] overlay push 0x{texture:016X} ignored: no D3D12 session yet \
                     (dx12CreateDevice has not run); Java re-pushes before the next blit"
                );
            }
            return;
        };
        if let Some(reason) = invalid {
            session.hud.clear();
            if session.hud.note_reject(&reason) {
                evidence(format!(
                    "[dx12-hud] overlay disabled: {reason} (the frame presents the world image \
                     only; Java re-pushes the GUI target before the next blit)"
                ));
            }
            counter!("native.surface.hud.invalid_push").inc();
            return;
        }
        let changed = session.hud.set(texture, size.0, size.1);
        counter!("native.surface.hud.push").inc();
        if changed {
            // The oracle logs the push only when the handle or size changed (`gHudTex` push is
            // per-frame): a line every frame would flood the sink.
            evidence(format!(
                "[dx12-hud] overlay set tex=0x{texture:016X} size={}x{} (native GUI target)",
                size.0, size.1
            ));
        }
    }

    // -- surfaces ----------------------------------------------------------

    /// `dx12CreateSurface`: create the DXGI flip swapchain for an HWND.
    ///
    /// The oracle creates it at the window's client size (1x1 when the client rect is empty) and
    /// does **not** fetch the back buffers here (`dx12_surface.cpp:432-441`, `:506-508`); the
    /// first `configure` does that, so a render thread cannot acquire before they exist.
    fn create_surface(&mut self, hwnd: u64) -> Result<u64, BridgeError> {
        if hwnd == 0 {
            return Err(BridgeError::Argument {
                message: "dx12CreateSurface: hwnd must not be 0 (no window to present to)"
                    .to_owned(),
            });
        }
        self.ensure_session()?;
        let raw_hwnd = hwnd;
        let hwnd = HWND(hwnd as usize as *mut core::ffi::c_void);
        let (width, height) = client_size(hwnd);
        // The Java `hdr=` push (`dx12SetHdrConfig`) is stored on the bridge; without a push the
        // environment override (`DX12_HDR`/`DX12_HDR_PAPER_WHITE`) still resolves here, so an
        // automation run keeps working exactly as before. The shipped default is `hdr=1` (auto:
        // SDR unless Windows HDR is on) and the decision is logged by the W2 surface layer.
        let hdr = self
            .hdr_config
            .unwrap_or_else(|| HdrConfig::from_env(0, 203));
        let config = SurfaceConfig {
            hdr,
            ..SurfaceConfig::new(hwnd, width, height)
        };
        let Bridge {
            session,
            surfaces,
            last_surface,
            ..
        } = self;
        let session = session.as_ref().ok_or(BridgeError::NotInitialized)?;
        let surface =
            Surface::create(&session.device, config).map_err(|source| BridgeError::Surface {
                kind: "create surface",
                source,
            })?;
        let tier = surface.tier().unwrap_or("?");
        let format = surface.format().dxgi().0;
        let hdr = u8::from(surface.is_hdr());
        let buffers = surface.buffer_count();
        let handle = surfaces.insert(surface);
        *last_surface = Some(handle);
        evidence(format!(
            "[dx12-native] createSurface ok handle=0x{handle:016X} hwnd=0x{raw_hwnd:016X} \
             initial={width}x{height} tier={tier} fmt={format} hdr={hdr} buffers={buffers}"
        ));
        counter!("native.surface.created").inc();
        Ok(handle)
    }

    /// `dx12SurfacePresentModes`: the 26.4 DXGI contract for the newest surface.
    ///
    /// Java calls this immediately after `dx12CreateSurface`, before it can pass a handle, so
    /// the answer comes from [`Self::last_surface`]. `IMMEDIATE` is only advertised when that
    /// swapchain was created with `ALLOW_TEARING`; `MAILBOX`/`FIFO` are always present.
    fn surface_present_modes(&self) -> &'static [i32] {
        let allow_tearing = self
            .last_surface
            .and_then(|handle| self.surfaces.get(handle).ok())
            .or_else(|| self.surfaces.values().last())
            .is_some_and(|surface| surface.allow_tearing());
        PresentMode::supported_ordinals(allow_tearing)
    }

    /// `dx12ConfigureSurface`: apply a `WM_SIZE`/initial configuration.
    ///
    /// Every `Ok` outcome returns `true` to Java (the oracle's `configureSurface` returns `true`
    /// for the unchanged and skipped guards too, `dx12_surface.cpp:527-563`); only a real failure
    /// is `false`, which Java turns into its own `SurfaceException`.
    fn configure_surface(
        &mut self,
        handle: u64,
        width: i32,
        height: i32,
        present_mode: i32,
    ) -> Result<(), BridgeError> {
        let width = non_negative_u32("width", width)?;
        let height = non_negative_u32("height", height)?;
        let mode = PresentMode::from_ordinal(present_mode).ok_or(BridgeError::Argument {
            message: format!(
                "dx12ConfigureSurface: present mode ordinal {present_mode} is not a \
                 GpuSurface.PresentMode"
            ),
        })?;
        let Bridge {
            session,
            surfaces,
            objects,
            encoders,
            active_surface,
            framegen,
            fg_surface,
            fg_attach_log,
            ..
        } = self;
        let session = session.as_mut().ok_or(BridgeError::NotInitialized)?;
        let surface = require_surface_mut(surfaces, objects, encoders, handle)?;

        // An FFX-created FI swapchain has no resize path: detach it (under device idle) before the
        // surface reconfigure, and quiesce the FG pair it belongs to (disable generation, clear the
        // callbacks, WaitForPresents, destroy FG then swapchain context, release the COM swapchain
        // — `FramegenRuntime::quiesce`, the SDK shutdown order). A following attach below recreates
        // the pair for the new size; if that fails the surface-owned swapchain remains.
        // A same-size configure is the oracle's `Unchanged` no-op; detaching and recreating the FG
        // pair there would pay the driver-shader compile again for no reason. Only a real
        // size/format change needs the detach.
        let size_changed = width != surface.width() || height != surface.height();
        if size_changed && surface.is_external_swapchain() {
            session
                .device
                .wait_idle(Some(DEFAULT_WAIT_TIMEOUT))
                .map_err(|source| BridgeError::Device { source })?;
            surface.release_external_swapchain();
            framegen.shutdown();
            *fg_surface = None;
            session.fg_hud = None;
            surface
                .restore_created_swapchain(&session.device, Some(DEFAULT_WAIT_TIMEOUT))
                .map_err(|source| BridgeError::Surface {
                    kind: "configure surface: detach FI swapchain",
                    source,
                })?;
            evidence(
                "[dx12-fg] live surface detached for reconfigure: surface-owned swapchain restored",
            );
        }

        let outcome = surface
            .configure(&session.device, width, height, mode)
            .map_err(|source| BridgeError::Surface {
                kind: "configure surface",
                source,
            })?;
        let configured = matches!(outcome, ConfigureOutcome::Configured { .. });
        if configured {
            *active_surface = Some(handle);
        }
        if let ConfigureOutcome::Configured {
            width,
            height,
            buffer_count,
            resized,
            recreated,
            format_changed,
        } = outcome
        {
            evidence(format!(
                "[dx12-native] configureSurface ok handle=0x{handle:016X} {width}x{height} \
                 mode={} buffers={buffer_count} resized={} recreated={} formatChanged={}",
                mode.ordinal(),
                u8::from(resized),
                u8::from(recreated),
                u8::from(format_changed)
            ));
        } else {
            diag!(
                Level::Debug,
                "[dx12-native] configureSurface ok handle=0x{handle:016X} outcome={outcome:?}"
            );
        }
        if configured && framegen.effective_enabled() {
            if let Some(owner) = *fg_surface {
                if owner != handle {
                    let line = format!(
                        "[dx12-fg] live attach skipped: surface 0x{owner:016X} already owns the FI \
                         swapchain; this surface keeps the surface-owned path"
                    );
                    if fg_attach_log.as_deref() != Some(&line) {
                        evidence(&line);
                        *fg_attach_log = Some(line);
                    }
                }
            } else {
                match framegen_attach(session, surface, framegen) {
                    Ok(()) => *fg_surface = Some(handle),
                    Err(line) => {
                        framegen.shutdown();
                        if fg_attach_log.as_deref() != Some(&line) {
                            evidence(&line);
                            *fg_attach_log = Some(line);
                        }
                    }
                }
            }
        }
        counter!("native.surface.configured").inc();
        Ok(())
    }

    /// `dx12AcquireSurface`: acquire the next back buffer (the guard is dropped immediately).
    fn acquire_surface(&mut self, handle: u64) -> Result<(), BridgeError> {
        let Bridge {
            session,
            surfaces,
            objects,
            encoders,
            ..
        } = self;
        let session = session.as_ref().ok_or(BridgeError::NotInitialized)?;
        let surface = require_surface_mut(surfaces, objects, encoders, handle)?;
        let acquired = surface
            .acquire(&session.device, Some(DEFAULT_WAIT_TIMEOUT))
            .map_err(|source| BridgeError::Surface {
                kind: "acquire surface",
                source,
            })?;
        let index = acquired.index();
        // The borrow ends here; the acquire/present state machine keeps the surface `Acquired`
        // until Java presents.
        diag!(
            Level::Debug,
            "[dx12-native] acquireSurface ok handle=0x{handle:016X} idx={index} \
             backBuffer=0x{:016X}",
            surface.back_buffer_handle()
        );
        counter!("native.surface.acquired").inc();
        Ok(())
    }

    /// `dx12PresentSurface`: present the acquired back buffer.
    ///
    /// The W2 layer classifies the DXGI status (occluded/mode-changed/failure) and records the
    /// surface present fence; a non-device-lost failure is reported, not fatal (the oracle logged
    /// and continued, `dx12_surface.cpp:1786-1824`).
    fn present_surface(&mut self, handle: u64) -> Result<(), BridgeError> {
        let (status, sync_interval, flags) = {
            let Bridge {
                session,
                surfaces,
                objects,
                encoders,
                ..
            } = self;
            let session = session.as_ref().ok_or(BridgeError::NotInitialized)?;
            let surface = require_surface_mut(surfaces, objects, encoders, handle)?;
            let vsync = surface.vsync();
            let outcome =
                surface
                    .present(&session.device, vsync)
                    .map_err(|source| BridgeError::Surface {
                        kind: "present surface",
                        source,
                    })?;
            (outcome.status, outcome.sync_interval, outcome.flags)
        };
        // One app-level Present per rendered frame; the FI swapchain presents generated frames
        // internally, and `FramegenRuntime::frames()` reports presented = rendered + generated.
        if self.fg_surface == Some(handle) {
            self.framegen.note_presented();
            self.amd_fg_log_stats_if_due();
        }
        diag!(
            Level::Debug,
            "[dx12-native] presentSurface ok handle=0x{handle:016X} status={status:?} \
             sync={sync_interval} flags={flags}"
        );
        if !matches!(status, PresentStatus::Presented | PresentStatus::Skipped) {
            evidence(format!(
                "[dx12-native] presentSurface handle=0x{handle:016X} status={status:?} -> suboptimal"
            ));
        }
        counter!("native.surface.presented").inc();
        // The oracle flushes deferred deletes after the present fence (`dx12_device.cpp:7252`);
        // this is the same call site for the synchronous path.
        let flushed = self.flush_deletes();
        diag!(
            Level::Debug,
            "[dx12-native] presentSurface: flushed={flushed} deferred delete(s)"
        );
        Ok(())
    }

    /// `dx12BlitSurface`: record the oracle's present step into the acquired back buffer.
    ///
    /// * null source -> the oracle's black clear (`dx12_surface.cpp:1407-1415`);
    /// * same-size same-format source -> `CopyTextureRegion` (the exact-size fast path);
    /// * any other size/format -> the fullscreen sampling blit (`crate::blit`), which is the
    ///   `render_scale != 100` path. A failure there is fail-soft: the black clear is recorded
    ///   instead, so the frame is always defined (the export is `void`).
    fn blit_surface(
        &mut self,
        ctx: u64,
        surface_handle: u64,
        texture: u64,
    ) -> Result<(), BridgeError> {
        let Bridge {
            session,
            encoders,
            objects,
            surfaces,
            fsr4,
            framegen,
            fsr4_path,
            fsr4_present_inputs,
            upscale_params,
            blit_mode_log,
            ..
        } = self;
        let session = session.as_mut().ok_or(BridgeError::NotInitialized)?;
        let (
            index,
            surface_width,
            surface_height,
            surface_format,
            hdr,
            paper_white_nits,
            back_buffer,
            rtv,
        ) = {
            let surface = require_surface_mut(surfaces, objects, encoders, surface_handle)?;
            let index = surface
                .acquired_index()
                .ok_or_else(|| BridgeError::Argument {
                    message:
                        "dx12BlitSurface: no acquired back buffer (call dx12AcquireSurface first)"
                            .to_owned(),
                })?;
            let back_buffer = surface
                .back_buffer(index)
                .ok_or(BridgeError::Argument {
                    message: format!(
                        "dx12BlitSurface: surface 0x{surface_handle:016X} has no back buffer {index}"
                    ),
                })?
                .clone();
            let rtv = surface.rtv_handle(index).ok_or(BridgeError::Argument {
                message: format!(
                    "dx12BlitSurface: surface 0x{surface_handle:016X} has no RTV for back buffer {index}"
                ),
            })?;
            (
                index,
                surface.width(),
                surface.height(),
                surface.format(),
                surface.is_hdr(),
                surface.hdr_config().paper_white_nits,
                back_buffer,
                rtv,
            )
        };
        let encoder = encoders.get_mut(ctx).map_err(|error| {
            match kind_of_handle(objects, surfaces, ctx) {
                Some(actual) => BridgeError::WrongKind {
                    handle: ctx,
                    expected: "command encoder",
                    actual,
                },
                None => error,
            }
        })?;
        if !encoder.context.is_open() {
            return Err(BridgeError::Command {
                kind: "blitSurface",
                source: CommandError::NoOpenList { op: "blitSurface" },
            });
        }
        let timing_key = encoder.gpu_timing_key();

        if texture == 0 {
            surface_raw::clear_back_buffer(
                &mut encoder.context,
                &back_buffer,
                rtv,
                surface_raw::CLEAR_BLACK,
            )?;
            evidence(format!(
                "[dx12-native] blitSurface ok handle=0x{surface_handle:016X} idx={index} \
                 path=clear rgba=({}, {}, {}, {}) (oracle null-source branch)",
                surface_raw::CLEAR_BLACK[0],
                surface_raw::CLEAR_BLACK[1],
                surface_raw::CLEAR_BLACK[2],
                surface_raw::CLEAR_BLACK[3]
            ));
            let present_callback = if framegen.is_active()
                && session.ensure_framegen_hud(objects, surface_format.dxgi(), paper_white_nits)
            {
                session.framegen_hud_copy(&mut encoder.context, objects)
            } else {
                None
            };
            framegen_prepare_frame(session, framegen, encoder, present_callback);
            return Ok(());
        }

        let source = match objects.get(texture) {
            Ok(object) => as_texture(object, texture)?,
            Err(error) => {
                return Err(match kind_of_handle(objects, surfaces, texture) {
                    Some(actual) => BridgeError::WrongKind {
                        handle: texture,
                        expected: "texture",
                        actual,
                    },
                    None => error,
                });
            }
        };
        let source_width = source.width();
        let source_height = source.height();
        let source_format = source.dxgi_format();
        let target_format = surface_format.dxgi();
        // W5.3c: copy the completed GUI target into the shadow ring *before* the world path, so the
        // blit's HUD-skip decision is based on the exact callback registration this frame will use.
        // A copy/arming failure leaves `present_callback` `None`: the blit composites the HUD and
        // the tail does not register the callback (no HUD-less frame, no double HUD).
        let fg_hud_ready = framegen.is_active()
            && session.ensure_framegen_hud(objects, target_format, paper_white_nits);
        let present_callback = if fg_hud_ready {
            session.framegen_hud_copy(&mut encoder.context, objects)
        } else {
            None
        };
        let compose_hud = present_callback.is_none();
        // The oracle's CAS predicate (`dx12_surface.cpp:1559-1566`): only the non-upscaler
        // sampled present sharpens, and only when `upscale_mode=1 && sharpness>0`. The same
        // predicate forces the draw over the exact-size copy, because the oracle has no copy
        // branch at all: a 1:1 CAS request must still run the 5-tap mask.
        let sharpen = sharpen_requested(*upscale_params);
        let draw_required = hdr || sharpen;
        let mode_line = format!(
            "[dx12-blit] present mode: hdr={} paperWhite={} nits cas={} sharpness={:.2} \
             variant={} (SDR copy fast path {})",
            u8::from(hdr),
            paper_white_nits,
            u8::from(sharpen),
            upscale_params.sharpness,
            BlitVariant::present(hdr, sharpen).name(),
            if draw_required {
                "bypassed"
            } else {
                "eligible"
            },
        );
        if blit_mode_log.as_deref() != Some(&mode_line) {
            evidence(&mode_line);
            *blit_mode_log = Some(mode_line);
        }
        // FSR4 owns the world upscale on the blit path (26.4's primary path). It uses the shared
        // capture when this frame has one, else the Java-pushed main-depth hint.
        let depth_hint = if fsr4_present_inputs.depth == 0 {
            None
        } else {
            objects
                .get(fsr4_present_inputs.depth)
                .ok()
                .and_then(|object| match object {
                    Object::Texture(texture) => Some(texture),
                    _ => None,
                })
        };
        if fsr4_blit_path(
            session,
            fsr4,
            fsr4_path,
            encoder,
            objects,
            source,
            surface_width,
            surface_height,
            target_format,
            &back_buffer,
            rtv,
            depth_hint,
            hdr,
            paper_white_nits,
            compose_hud,
            false,
        ) {
            framegen_prepare_frame(session, framegen, encoder, present_callback);
            return Ok(());
        }
        let same_shape = !draw_required
            && source_width == surface_width
            && source_height == surface_height
            && source_format.0 == target_format.0;
        if !same_shape {
            // `CopyTextureRegion` cannot scale and cannot convert format, so a render-resolution
            // source (the shipped `render_scale=67` path) or a format-mismatched one takes the
            // oracle's fullscreen sampling blit (`blitSurfaceReal`'s draw,
            // `dx12_surface.cpp:1497-1617`). The PSO compile/create and the descriptor write all
            // happen before the first back-buffer barrier, so a failure leaves the back buffer
            // in `COMMON` and the oracle's black clear below is still a defined frame: the
            // export is `void`, so the game cannot observe an exception and must keep rendering.
            let Session {
                device,
                pipeline_cache,
                roots,
                blit: blit_pipelines,
                gpu_timing,
                ..
            } = session;
            let sampleable = !source.is_volume() && !source.usage().cubemap_compatible();
            let variant = BlitVariant::present(hdr, sharpen);
            let values = BlitParamValues::for_variant(
                variant,
                paper_white_nits,
                upscale_params.sharpness,
                source_width,
                source_height,
            );
            let pipeline = if sampleable {
                match blit_pipelines.pipeline_for(
                    device,
                    pipeline_cache,
                    roots,
                    target_format,
                    variant,
                ) {
                    Ok(pipeline) => Some(pipeline),
                    Err(error) => {
                        warn_scaled_blit_fallback_once(&error.to_string());
                        None
                    }
                }
            } else {
                warn_scaled_blit_fallback_once(
                    "a volume/cubemap source cannot be sampled by the 2D blit shader",
                );
                None
            };
            let back_buffer_view = blit::ScaledBackBuffer {
                back_buffer: &back_buffer,
                rtv,
                width: surface_width,
                height: surface_height,
            };
            if let Some(pipeline) = pipeline {
                encoder.gpu_pass_begin(gpu_timing, device, GpuPass::PresentBlit);
                let blitted = blit::record_scaled_blit(
                    &mut encoder.context,
                    device,
                    blit_pipelines,
                    &pipeline,
                    source,
                    &back_buffer_view,
                    variant,
                    values,
                );
                encoder.gpu_pass_end(gpu_timing, GpuPass::PresentBlit);
                if let Err(error) = blitted {
                    diag!(
                        Level::Warn,
                        "[dx12-blit] fullscreen scaled blit failed: {error}; falling back to the \
                         black clear"
                    );
                    counter!("native.surface.blit.scaled_failed").inc();
                    warn_scaled_blit_fallback_once(&error.to_string());
                } else {
                    diag!(
                        Level::Debug,
                        "[dx12-native] blitSurface: scaled blit {source_width}x{source_height} \
                         fmt={} -> back buffer {surface_width}x{surface_height} fmt={}",
                        source_format.0,
                        target_format.0
                    );
                    first_scaled_blit_evidence(
                        surface_handle,
                        index,
                        (source_width, source_height, source_format.0),
                        (surface_width, surface_height, target_format.0),
                    );
                    // Ordering contract: the world image is in the back buffer, now the
                    // `hud_native` overlay composites over it, and only then does Java
                    // submit/present (the oracle's order, `dx12_surface.cpp:1681-1715`).
                    if compose_hud {
                        session.compose_hud_overlay(
                            objects,
                            &mut encoder.context,
                            timing_key,
                            &back_buffer_view,
                            target_format,
                            "scaled",
                            hdr,
                            paper_white_nits,
                        );
                    }
                    counter!("native.surface.blit.ok").inc();
                    framegen_prepare_frame(session, framegen, encoder, present_callback);
                    return Ok(());
                }
            }
            surface_raw::clear_back_buffer(
                &mut encoder.context,
                &back_buffer,
                rtv,
                surface_raw::CLEAR_BLACK,
            )?;
            evidence(format!(
                "[dx12-native] blitSurface handle=0x{surface_handle:016X} idx={index} path=clear \
                 (scaled blit unavailable; recorded the oracle black clear)"
            ));
            framegen_prepare_frame(session, framegen, encoder, present_callback);
            return Ok(());
        }

        encoder
            .context
            .transition_texture(source, ResourceUse::CopySource)
            .map_err(|source| BridgeError::Command {
                kind: "blitSurface: source transition",
                source,
            })?;
        encoder.gpu_pass_begin(
            &mut session.gpu_timing,
            &session.device,
            GpuPass::PresentBlit,
        );
        let copied = surface_raw::copy_to_back_buffer(
            &mut encoder.context,
            &back_buffer,
            source,
            surface_width,
            surface_height,
        );
        encoder.gpu_pass_end(&mut session.gpu_timing, GpuPass::PresentBlit);
        copied?;
        evidence(format!(
            "[dx12-native] blitSurface ok handle=0x{surface_handle:016X} idx={index} \
             path=copy src=0x{texture:016X} {surface_width}x{surface_height} fmt={}",
            surface_format.dxgi().0
        ));
        // The exact-size copy leaves the same world image in the back buffer as the scaled
        // blit, so the overlay composites over it here too (`hud_native=1` with
        // `render_scale=100` takes this path every frame).
        let back_buffer_view = blit::ScaledBackBuffer {
            back_buffer: &back_buffer,
            rtv,
            width: surface_width,
            height: surface_height,
        };
        if compose_hud {
            session.compose_hud_overlay(
                objects,
                &mut encoder.context,
                timing_key,
                &back_buffer_view,
                target_format,
                "copy",
                hdr,
                paper_white_nits,
            );
        }
        counter!("native.surface.blit.ok").inc();
        framegen_prepare_frame(session, framegen, encoder, present_callback);
        Ok(())
    }

    /// `dx12DestroySurface`: drain the queue, release the back buffers, destroy the swapchain.
    fn destroy_surface(&mut self, handle: u64) -> Result<(), BridgeError> {
        let was_fg = self.fg_surface == Some(handle);
        let mut surface = self.surfaces.take(handle)?;
        if self.last_surface == Some(handle) {
            self.last_surface = None;
        }
        let result = match self.session.as_ref() {
            Some(session) => surface
                .teardown(&session.device, Some(DEFAULT_WAIT_TIMEOUT))
                .map_err(|source| BridgeError::Surface {
                    kind: "destroy surface",
                    source,
                }),
            None => Err(BridgeError::NotInitialized),
        };
        if self.active_surface == Some(handle) {
            self.active_surface = None;
        }
        // `teardown` drained the queue (signal + wait of the surface fence), so every deferred
        // delete the GPU may have referenced is releasable from a *whole-queue* idle state only:
        // an open list on another encoder would still make `drain_all` unsafe.
        let idle = self.session.as_ref().is_some_and(|session| {
            session.sync.open_lists() == 0
                && session.device.fence().get_completed() >= session.sync.queue_fence_value()
        });
        let flushed = if idle {
            self.drain_deletes()
        } else {
            self.flush_deletes()
        };
        evidence(format!(
            "[dx12-native] destroySurface done handle=0x{handle:016X} flushed={flushed} \
             idle={idle}"
        ));
        if was_fg {
            // `teardown` already drained; destroy the FG contexts before the surface drops the last
            // FI swapchain reference (the oracle's `amdFgShutdown` is device-idle first).
            // `shutdown` is `quiesce`: configure-disable -> clear callbacks -> WaitForPresents ->
            // destroy FG -> destroy swapchain -> release COM.
            evidence("[dx12-fg] live teardown: waiting device idle before destroying the FG pair");
            surface.release_external_swapchain();
            if let Some(session) = self.session.as_ref() {
                let _ = session.device.wait_idle(Some(DEFAULT_WAIT_TIMEOUT));
            }
            evidence("[dx12-fg] live teardown: device idle; destroying the FG pair");
            self.framegen.shutdown();
            self.fg_surface = None;
            if let Some(session) = self.session.as_mut() {
                // The callback state holds the HUD PSO/shadow ring; the FG contexts that could
                // still call it are gone, so drop it before a possible re-attach rebuilds it.
                session.fg_hud = None;
            }
            evidence("[dx12-fg] live surface destroyed: FG contexts + FI swapchain released");
        }
        counter!("native.surface.destroyed").inc();
        drop(surface);
        result
    }

    /// `dx12GetBackBufferHandle`: the raw COM pointer of the acquired back buffer, or 0.
    fn surface_back_buffer_handle(&self, handle: u64) -> Result<u64, BridgeError> {
        let surface = self.surfaces.get(handle)?;
        Ok(surface.back_buffer_handle() as u64)
    }

    /// `dx12IsSurfaceSuboptimal`.
    fn surface_is_suboptimal(&self, handle: u64) -> Result<bool, BridgeError> {
        Ok(self.surfaces.get(handle)?.is_suboptimal())
    }

    /// `dx12GetActiveSurfaceHandle`: the oracle's `gActiveSurface`, as the registry handle.
    fn active_surface_handle(&self) -> u64 {
        self.active_surface.unwrap_or(0)
    }

    /// Raw `ID3D12Device*` for Java interop/diagnostics (0 before device creation).
    fn device_raw_handle(&self) -> u64 {
        self.session
            .as_ref()
            .map(|session| session.device.raw_device() as *const _ as usize as u64)
            .unwrap_or(0)
    }

    /// Raw `ID3D12CommandQueue*` for Java interop/diagnostics.
    fn queue_raw_handle(&self) -> u64 {
        self.session
            .as_ref()
            .map(|session| session.device.queue().raw() as *const _ as usize as u64)
            .unwrap_or(0)
    }

    /// The active surface's current back-buffer colour resource, or 0.
    fn active_color_texture_handle(&self) -> u64 {
        self.active_surface
            .and_then(|handle| self.surfaces.get(handle).ok())
            .map(|surface| surface.back_buffer_handle() as u64)
            .unwrap_or(0)
    }

    /// The oracle's adapter-list JSON (bound adapter; the settings UI parser only needs
    /// `name`/`luid`/`vid`/`did`/`vram_gb`).
    fn adapters_json(&self) -> String {
        let Some(session) = self.session.as_ref() else {
            return "[]".to_owned();
        };
        let info = session.device.adapter_info();
        let name = info.name.replace('\\', "\\\\").replace('"', "\\\"");
        format!(
            "[{{\"name\":\"{name}\",\"luid\":\"{}\",\"vid\":\"0x{:04X}\",\"did\":\"0x{:04X}\",\"vram_gb\":{}}}]",
            info.luid.text(),
            info.vendor_id,
            info.device_id,
            info.dedicated_video_memory / (1024 * 1024 * 1024)
        )
    }

    /// `dx12ReadbackSurfacePixels`: a serializing 3x3 RGBA sample of the current back buffer.
    ///
    /// Mirrors the oracle's diagnostic (`dx12_surface.cpp:1886-2029`): wait idle, copy the whole
    /// back buffer into a READBACK buffer with a one-shot list, wait the fence, sample the nine
    /// positions `(0, 0)`, `(w/2, 0)`, `(w-1, 0)`, `(0, h/2)`, … `(w-1, h-1)`. The buffer index
    /// falls back the way the oracle does (acquired -> last presented/blit -> swapchain current)
    /// so the sample is the frame the renderer just wrote, not the next unused buffer.
    ///
    /// **Packed-int convention (`int[36]`)**: row-major over the 3x3 sample grid, four `int`s per
    /// sample, `[r, g, b, a]` in that order (the JVM `int` is a value, not a byte reinterpretation,
    /// so there is no endianness question). `r/g/b/a` are 0..=255. For `R8G8B8A8_UNORM` the texel
    /// bytes are already `r,g,b,a`; HDR10 (`R10G10B10A2_UNORM`) channels are scaled from 10 bits
    /// and are **not** PQ-decoded (§7 #17); `B8G8R8A8_UNORM` is not a format the Rust swapchain
    /// creates (the oracle's dump accepts it, §17). Row 0 of the frame is the top of the window, so
    /// sample 0 is the top-left texel.
    fn readback_surface_pixels(&mut self, handle: u64) -> Result<Vec<i32>, BridgeError> {
        let readback = self.read_back_buffer_bytes(handle)?;
        let pixels = sample_back_buffer(
            &readback.bytes,
            readback.pitch,
            readback.width,
            readback.height,
            readback.format,
        );
        evidence(format!(
            "[dx12-native] readbackSurfacePixels ok handle=0x{handle:016X} idx={} \
             {}x{} fmt={} fence={} centre=({}, {}, {}, {})",
            readback.index,
            readback.width,
            readback.height,
            readback.format.0,
            readback.fence,
            pixels[16],
            pixels[17],
            pixels[18],
            pixels[19]
        ));
        counter!("native.surface.readback").inc();
        Ok(pixels.to_vec())
    }

    /// Copy the current back buffer into a READBACK buffer and return its raw bytes.
    ///
    /// Shared by the 3x3 `dx12ReadbackSurfacePixels` diagnostic and the HDR10/CAS GPU probes
    /// (which need whole rows: 10-bit PQ code values and a high-frequency-energy A/B cannot be
    /// measured from three samples).
    ///
    /// The index and the idle ordering come from [`Surface::capture_presented_index`]: the
    /// oracle's acquired-then-last-blit selection, ordered after the queue and the recorded present
    /// fences. A capture therefore reads the frame the renderer just presented at the
    /// **swapchain** size, never the next unused buffer and never the render-target resolution.
    ///
    /// [`Surface::capture_presented_index`]: redstone_gpu::Surface::capture_presented_index
    fn read_back_buffer_bytes(&mut self, handle: u64) -> Result<BackBufferReadback, BridgeError> {
        let Bridge {
            session, surfaces, ..
        } = self;
        let session = session.as_ref().ok_or(BridgeError::NotInitialized)?;
        let device = &session.device;
        let surface = surfaces.get_mut(handle)?;
        let index = surface
            .capture_presented_index(device, Some(DEFAULT_WAIT_TIMEOUT))
            .map_err(|source| BridgeError::Surface {
                kind: "presented-frame readback ordering",
                source,
            })?;
        let back_buffer = surface
            .back_buffer(index)
            .ok_or(BridgeError::Argument {
                message: format!(
                    "dx12ReadbackSurfacePixels: surface 0x{handle:016X} has no back buffer {index}"
                ),
            })?
            .clone();
        let width = surface.width();
        let height = surface.height();
        let format = surface.format().dxgi();
        let row_pitch = aligned_pitch(width, 4)?;
        let total = u64::from(row_pitch) * u64::from(height);
        let description =
            BufferDescription::for_buffer(BRIDGE_BUFFER_STRIDE, total).map_err(|source| {
                BridgeError::Contract {
                    kind: "readback surface",
                    source,
                }
            })?;
        let mut staging =
            Buffer::create(device, BufferUsage::READBACK, description).map_err(|source| {
                BridgeError::Resource {
                    kind: "readback surface staging",
                    source,
                }
            })?;
        let value = surface_raw::read_back_buffer(
            device,
            &back_buffer,
            format,
            width,
            height,
            row_pitch,
            staging.raw(),
        )?;
        // The readback signalled the device fence itself; Java's fence token is
        // `dx12GetFenceValue() + 1`, so the shared counter must not lag the hardware fence or a
        // later token could complete before the frame's submit (`state.rs` section 1.1).
        let queue_fence = session.sync.update_queue_fence(value);
        let bytes = {
            let range =
                staging
                    .map(MapAccess::Read, 0, total)
                    .map_err(|source| BridgeError::Resource {
                        kind: "readback surface map",
                        source,
                    })?;
            range.as_slice().to_vec()
        };
        staging.unmap();
        Ok(BackBufferReadback {
            bytes,
            pitch: row_pitch,
            width,
            height,
            format,
            index,
            fence: queue_fence,
        })
    }

    /// `dx12DumpSurfaceToPpm`: write the presented swapchain back buffer to a top-down P6 PPM.
    ///
    /// The readback ordering and copy are [`Self::read_back_buffer_bytes`] (the oracle's
    /// `deviceWaitIdle` + one-shot copy + fence wait + map, `jni_bridge_p5.cpp:699-790`); this
    /// method only encodes the staged bytes and writes them. The footprint format is the
    /// swapchain's own format, so the file dimensions are the **window/swapchain** resolution (the
    /// bench's 1280x720), not the render resolution and not the vanilla screenshot's flipped
    /// render-target size. Row 0 of the file is the top row of the window
    /// ([`crate::surface_dump`] documents the channel/PQ rules).
    fn dump_surface_to_ppm(
        &mut self,
        handle: u64,
        path: &str,
    ) -> Result<surface_dump::DumpReport, BridgeError> {
        let readback = self.read_back_buffer_bytes(handle)?;
        let paper_white_nits = self.surfaces.get(handle)?.hdr_config().paper_white_nits;
        let report = surface_dump::write_ppm(
            std::path::Path::new(path),
            &readback.bytes,
            readback.pitch,
            readback.width,
            readback.height,
            readback.format,
            paper_white_nits,
        )
        .map_err(|source| BridgeError::PresentDump {
            message: source.to_string(),
        })?;
        evidence(format!(
            "[dx12-native] dumpSurfaceToPpm ok path=\"{path}\" idx={} {}x{} fmt={} hdrDecoded={} \
             paperWhite={} bytes={} rowOrder=top-down",
            readback.index,
            report.width,
            report.height,
            report.format,
            u8::from(report.hdr_decoded),
            report.paper_white_nits,
            report.bytes
        ));
        counter!("native.surface.dumped").inc();
        Ok(report)
    }

    // -- the oracle's resource self-test ----------------------------------

    /// `runResourceSelfTest` (`native/src/dx12_device.cpp:2001-2044`), using the same JNI paths.
    ///
    /// Creates a texture, a buffer with a write-only map round trip, a sampler and an SRV, then
    /// destroys them in the oracle's order. If a step fails, the objects created before it are
    /// destroyed, so a failed probe does not leak handles. Submits no GPU work.
    fn resource_self_test(&mut self) -> Result<String, BridgeError> {
        let mut created: Vec<u64> = Vec::new();
        let result = self.self_test_steps(&mut created);
        for handle in created.into_iter().rev() {
            if let Err(error) = self.destroy(handle) {
                diag!(
                    Level::Warn,
                    "[dx12-native] self-test cleanup failed handle=0x{handle:016X}: {error}"
                );
            }
        }
        result
    }

    fn self_test_steps(&mut self, created: &mut Vec<u64>) -> Result<String, BridgeError> {
        // 1) texture: RGBA8_UNORM (ordinal 6), 64x64, TEXTURE_BINDING | RENDER_ATTACHMENT.
        let texture = self.create_texture(4 | 8, 6, 64, 64, 1, 1)?;
        created.push(texture);
        // 2) buffer: VERTEX | COPY_DST | MAP_WRITE (32 | 8 | 2), 1024 bytes — UPLOAD heap.
        let buffer = self.create_buffer(32 | 8 | 2, 1024)?;
        created.push(buffer);
        // 3) map write-only, fill, verify through the same mapping (the oracle's exact check;
        // a MAP_READ access would be rejected because usage 42 has no MAP_READ bit).
        let data_ok = {
            let pointer = self.map_buffer_ptr(buffer, 0, 1024, MapAccess::Write)?;
            // SAFETY: `map_buffer_ptr` validated `[0, 1024)` against this buffer's declared size
            // and the buffer is host-visible UPLOAD memory; the mapping stays live until unmap.
            unsafe { std::ptr::write_bytes(pointer, 0x5A, 1024) };
            // SAFETY: same live mapping, same 1024-byte length.
            unsafe { *pointer == 0x5A && *pointer.add(1023) == 0x5A }
        };
        self.unmap(buffer)?;
        // 4) sampler: REPEAT/REPEAT, NEAREST/NEAREST, anisotropy 1, maxLod 16.
        let sampler = self.create_sampler(0, 0, 0, 0, 1, 16.0)?;
        created.push(sampler);
        // 5) SRV over the whole texture (base mip 0, one level).
        let view = self.create_texture_view(texture, 0, 1)?;
        created.push(view);

        let texture_name = {
            let object = self.objects.get(texture)?;
            let kind = object.kind();
            let Object::Texture(texture) = object else {
                return Err(BridgeError::WrongKind {
                    handle: texture,
                    expected: "texture",
                    actual: kind,
                });
            };
            texture.debug_name().to_owned()
        };
        let (buffer_heap, buffer_size, buffer_stride) = {
            let object = self.objects.get(buffer)?;
            match object {
                Object::Buffer(buffer) => (
                    buffer.heap().name(),
                    buffer.size(),
                    buffer.description().stride().get(),
                ),
                other => {
                    return Err(BridgeError::WrongKind {
                        handle: buffer,
                        expected: "buffer",
                        actual: other.kind(),
                    });
                }
            }
        };
        let sampler_slot = match self.objects.get(sampler)? {
            Object::Sampler(sampler) => sampler.slot().to_string(),
            other => {
                return Err(BridgeError::WrongKind {
                    handle: sampler,
                    expected: "sampler",
                    actual: other.kind(),
                });
            }
        };
        let view_slot = match self.objects.get(view)? {
            Object::TextureView { view, .. } => view.slot().index(),
            other => {
                return Err(BridgeError::WrongKind {
                    handle: view,
                    expected: "texture view",
                    actual: other.kind(),
                });
            }
        };

        if !data_ok {
            // The oracle reports a mismatch inside the OK line rather than failing the probe.
            diag!(
                Level::Error,
                "[dx12-native] resource self-test: map write/read MISMATCH on {texture_name}"
            );
            counter!("native.self_test.mismatch").inc();
        }
        let report = format!(
            "SELF-TEST OK (map write/read {}); tex={texture_name}; srv={view_slot} \
             sampler={sampler_slot} buffer(heap={buffer_heap} size={buffer_size} \
             stride={buffer_stride}) gpu_work=0",
            if data_ok { "verified" } else { "MISMATCH" }
        );
        evidence(format!("[dx12-native] {report}"));
        counter!("native.self_test.ok").inc();
        Ok(report)
    }
}

/// Clamp a Java mip range into the texture's chain.
///
/// [`SrvViewDescription::for_texture`](redstone_gpu::resource::SrvViewDescription::for_texture)
/// rejects an out-of-range request, but the ABI boundary must not fail where the C++ build
/// succeeded (the oracle's `std::max(1, mipLevels)` / `std::max(0, baseMipLevel)`,
/// `native/src/dx12_device.cpp:1879-1896`). The clamp keeps the typed API strict for Rust callers
/// and reproduces the oracle's forgiving boundary; the warning fires once per process.
fn clamp_view_mips(description: &TextureDescription, base_mip: i32, mip_levels: i32) -> (u32, u32) {
    let mips = description.mip_levels();
    let requested_base = base_mip.max(0) as u32;
    let requested_levels = mip_levels.max(1) as u32;
    let base = requested_base.min(mips.saturating_sub(1));
    let levels = requested_levels.min(mips - base);
    if base != requested_base || levels != requested_levels {
        static WARNED: AtomicBool = AtomicBool::new(false);
        if !WARNED.swap(true, Ordering::Relaxed) {
            diag!(
                Level::Warn,
                "[dx12-native] createTextureView clamped mip range (base={requested_base} \
                 levels={requested_levels}) to (base={base} levels={levels}) for a {mips}-mip \
                 texture; later clamps are silent"
            );
        }
    }
    (base, levels)
}

// ---------------------------------------------------------------------------
// Argument decoding and registry lookups
// ---------------------------------------------------------------------------

fn non_negative_u64(field: &'static str, value: i64) -> Result<u64, BridgeError> {
    u64::try_from(value).map_err(|_| BridgeError::Argument {
        message: format!("{field} must not be negative (got {value})"),
    })
}

fn non_negative_u32(field: &'static str, value: i32) -> Result<u32, BridgeError> {
    u32::try_from(value).map_err(|_| BridgeError::Argument {
        message: format!("{field} must not be negative (got {value})"),
    })
}

// ---------------------------------------------------------------------------
// Render-pass / draw argument decoding
// ---------------------------------------------------------------------------

/// Translate `dx12BeginRenderPass`'s single `(x, y, w, h)` rect into W2's optional render area.
///
/// 26.4's contract is viewport = full attachment, scissor = render area, but the ABI carries only
/// one rect (the oracle applied it to both). `Dx12CommandEncoderBackend.createRenderPass` therefore
/// always passes the **full attachment** and re-applies a sub-rectangle through `dx12SetScissor`,
/// so that exact shape becomes `None` (full-attachment scissor). A genuinely smaller rect becomes
/// the pass scissor. A rect that is not inside the attachment is clamped to the full attachment
/// with one debug line instead of failing the pass: the oracle would have set an oversized
/// viewport/scissor and let D3D12 clip it, and Java has no way to observe a `void` export failing.
fn render_area_for(area: [i32; 4], attachment: (u32, u32)) -> Option<ScissorRect> {
    let [x, y, width, height] = area;
    let (attachment_width, attachment_height) = attachment;
    if width <= 0 || height <= 0 {
        return None;
    }
    let Ok(x) = u32::try_from(x) else {
        return None;
    };
    let Ok(y) = u32::try_from(y) else {
        return None;
    };
    let (width, height) = (width as u32, height as u32);
    if x == 0 && y == 0 && width >= attachment_width && height >= attachment_height {
        return None;
    }
    let inside = x
        .checked_add(width)
        .is_some_and(|right| right <= attachment_width)
        && y.checked_add(height)
            .is_some_and(|bottom| bottom <= attachment_height);
    if !inside {
        diag!(
            Level::Debug,
            "[dx12-native] beginRenderPass render area {x},{y} {width}x{height} is not inside the \
             {attachment_width}x{attachment_height} attachment; the pass uses the full attachment \
             as its scissor (a caller re-applies the clip through dx12SetScissor)"
        );
        return None;
    }
    ScissorRect::new(x, y, width, height).ok()
}

/// Translate `dx12SetScissor`'s GL-style rect into a D3D12 scissor, clamped like the runtime.
///
/// D3D12 clamps a scissor rectangle to the render target, so `max(0, x)` / `max(0, y)` with a
/// recomputed extent reproduces the oracle's `D3D12_RECT{x, y, x + w, y + h}` for negative or
/// oversized coordinates. `None` means the rect is empty (clips everything in D3D12) — W2's
/// `ScissorRect` cannot express that, so the caller skips the call.
fn scissor_from_java(area: [i32; 4]) -> Option<ScissorRect> {
    let [x, y, width, height] = area;
    let left = i64::from(x).max(0);
    let top = i64::from(y).max(0);
    let right = (i64::from(x) + i64::from(width)).max(0);
    let bottom = (i64::from(y) + i64::from(height)).max(0);
    let (width, height) = (right - left, bottom - top);
    if width <= 0 || height <= 0 {
        return None;
    }
    let (left, top) = (u32::try_from(left).ok()?, u32::try_from(top).ok()?);
    let (width, height) = (u32::try_from(width).ok()?, u32::try_from(height).ok()?);
    ScissorRect::new(left, top, width, height).ok()
}

/// Decode a `dx12Clear*TextureRegion` rect; `None` is the oracle's empty-region no-op.
fn clear_region(area: [i32; 4], export: &'static str) -> Result<Option<ScissorRect>, BridgeError> {
    let [x, y, width, height] = area;
    if width <= 0 || height <= 0 {
        return Ok(None);
    }
    let x = non_negative_u32("x", x)?;
    let y = non_negative_u32("y", y)?;
    let width = non_negative_u32("w", width)?;
    let height = non_negative_u32("h", height)?;
    ScissorRect::new(x, y, width, height)
        .map(Some)
        .map_err(|source| BridgeError::Contract {
            kind: export,
            source,
        })
}

/// The structure stride a `dx12PushDescriptors` type-5/6 entry carries in `texelFormats[i]`.
///
/// The oracle used `max(1, texelFormat)` as `StructureByteStride`; a zero or negative stride would
/// make D3D12 read a zero-stride buffer, so the ABI boundary rejects it instead of inventing 1.
fn push_stride(value: i32) -> Result<StrideBytes, BridgeError> {
    let bytes = u32::try_from(value)
        .ok()
        .filter(|bytes| *bytes > 0)
        .ok_or_else(|| BridgeError::Argument {
            message: format!(
                "dx12PushDescriptors: structure stride must be a positive byte count (got {value})"
            ),
        })?;
    StrideBytes::new(bytes).map_err(|source| BridgeError::Contract {
        kind: "pushDescriptors structure stride",
        source,
    })
}

/// One-time evidence that a render pass really opened through this bridge.
///
/// Per-pass lines stay at DEBUG (in-world there are hundreds of passes per frame); this single
/// line is what a non-verbose client run can grep for.
fn first_render_pass_evidence(
    handle: u64,
    colors: usize,
    attachment: (u32, u32),
    scissor: ScissorRect,
) {
    static FIRST: AtomicBool = AtomicBool::new(false);
    if FIRST.swap(true, Ordering::Relaxed) {
        return;
    }
    evidence(format!(
        "[dx12-native] beginRenderPass (first) ctx=0x{handle:016X} colors={colors} \
         attachment={}x{} viewport=full scissor={},{} {}x{}",
        attachment.0,
        attachment.1,
        scissor.x(),
        scissor.y(),
        scissor.width(),
        scissor.height()
    ));
}

/// One-time evidence that a descriptor table was pushed and bound.
fn first_push_evidence(handle: u64, bindings: usize, requests: &[PushBindingRequest]) {
    static FIRST: AtomicBool = AtomicBool::new(false);
    if FIRST.swap(true, Ordering::Relaxed) {
        return;
    }
    let cbv = requests
        .iter()
        .filter(|request| request.kind == PushBindingKind::ConstantBuffer)
        .count();
    let srv = requests
        .iter()
        .filter(|request| {
            matches!(
                request.kind,
                PushBindingKind::Texture
                    | PushBindingKind::TexelBuffer
                    | PushBindingKind::StructuredBuffer
            )
        })
        .count();
    let uav = requests
        .iter()
        .filter(|request| request.kind == PushBindingKind::StorageBuffer)
        .count();
    evidence(format!(
        "[dx12-native] pushDescriptors (first) ctx=0x{handle:016X} bindings={bindings} \
         cbv={cbv} srv={srv} uav={uav}"
    ));
}

/// One-time evidence that the first draw of each shape reached the GPU list.
///
/// One flag per export: a shared flag would report only whichever draw came first, which is
/// exactly the ambiguity this line exists to remove.
fn first_draw_evidence(handle: u64, what: &'static str, count: u64) {
    static FIRST_DRAW: AtomicBool = AtomicBool::new(false);
    static FIRST_DRAW_INDEXED: AtomicBool = AtomicBool::new(false);
    static FIRST_DRAW_INDEXED_BATCH: AtomicBool = AtomicBool::new(false);
    static FIRST_DRAW_INDIRECT: AtomicBool = AtomicBool::new(false);
    static FIRST_DRAW_INDEXED_INDIRECT: AtomicBool = AtomicBool::new(false);
    static FIRST_DRAW_INDEXED_INDIRECT_COUNT: AtomicBool = AtomicBool::new(false);
    let first = match what {
        "draw" => !FIRST_DRAW.swap(true, Ordering::Relaxed),
        "drawIndexed" => !FIRST_DRAW_INDEXED.swap(true, Ordering::Relaxed),
        "drawIndexedBatch" => !FIRST_DRAW_INDEXED_BATCH.swap(true, Ordering::Relaxed),
        "drawIndirect" => !FIRST_DRAW_INDIRECT.swap(true, Ordering::Relaxed),
        "drawIndexedIndirect" => !FIRST_DRAW_INDEXED_INDIRECT.swap(true, Ordering::Relaxed),
        "drawIndexedIndirectCount" => {
            !FIRST_DRAW_INDEXED_INDIRECT_COUNT.swap(true, Ordering::Relaxed)
        }
        _ => false,
    };
    if !first {
        return;
    }
    evidence(format!(
        "[dx12-native] {what} (first) ctx=0x{handle:016X} count={count} recorded on the open \
         command list"
    ));
}

/// Count (and warn once) a degenerate scissor that D3D12 would clip everything with.
fn note_empty_scissor(area: [i32; 4]) {
    static EMPTY: AtomicU64 = AtomicU64::new(0);
    static WARNED: AtomicBool = AtomicBool::new(false);
    let count = EMPTY.fetch_add(1, Ordering::Relaxed) + 1;
    if !WARNED.swap(true, Ordering::Relaxed) {
        diag!(
            Level::Warn,
            "[dx12-native] dx12SetScissor got a degenerate rect {:?} (empty after clamping): \
             D3D12 would clip every fragment, but W2's ScissorRect cannot express an empty \
             rectangle, so the previous scissor stays. Later occurrences are counted in \
             native.scissor.empty only",
            area
        );
    }
    counter!("native.scissor.empty").inc();
    diag!(
        Level::Debug,
        "[dx12-native] dx12SetScissor skipped empty rect {area:?} (total {count})"
    );
}

/// Turn a failed command-encoder lookup into the most specific error available.
///
/// A handle that names a live *resource* is a kind bug (`dx12Submit(ctx = texture)`), not a
/// stale handle; keeping the kinds separate is what makes that diagnosable from Java.
fn encoder_lookup_error(
    objects: &HandleTable<Object>,
    handle: u64,
    fallback: BridgeError,
) -> BridgeError {
    match objects.get(handle) {
        Ok(object) => BridgeError::WrongKind {
            handle,
            expected: "command encoder",
            actual: object.kind(),
        },
        Err(_) => fallback,
    }
}

/// Turn a failed pipeline lookup into the most specific error available.
///
/// A pipeline handle that names a texture/encoder/surface is a kind bug, not a stale handle;
/// the message says which kind it actually is so a Java call-site swap is visible.
fn pipeline_lookup_error(
    objects: &HandleTable<Object>,
    encoders: &HandleTable<CommandEncoder>,
    surfaces: &HandleTable<Surface>,
    handle: u64,
    fallback: BridgeError,
) -> BridgeError {
    if let Ok(object) = objects.get(handle) {
        return BridgeError::WrongKind {
            handle,
            expected: "graphics pipeline",
            actual: object.kind(),
        };
    }
    if encoders.get(handle).is_ok() {
        return BridgeError::WrongKind {
            handle,
            expected: "graphics pipeline",
            actual: "command encoder",
        };
    }
    if surfaces.get(handle).is_ok() {
        return BridgeError::WrongKind {
            handle,
            expected: "graphics pipeline",
            actual: "surface",
        };
    }
    fallback
}

/// Whether a W2 pipeline error is a deterministic data error (throw) rather than a D3D12/runtime
/// failure (log and return 0, so the Java frontend skips the pipeline non-fatally).
fn is_pipeline_data_error(error: &PipelineError) -> bool {
    if error.is_device_lost() {
        return false;
    }
    matches!(
        error,
        PipelineError::EmptyShaderBytecode { .. }
            | PipelineError::TooManyColorTargets { .. }
            | PipelineError::VertexSlotOutOfRange { .. }
            | PipelineError::VertexFormat { .. }
            | PipelineError::DuplicateRegister { .. }
            | PipelineError::DepthFormat { .. }
            | PipelineError::Resource(_)
            | PipelineError::Contract(_)
    )
}

/// Log a shader-compile failure and count it; the fixed contract is "return 0, do not throw".
fn report_pipeline_build_error(error: &PipelineBuildError) {
    redstone_diag::log(
        Level::Error,
        format!(
            "[dx12-native] createGraphicsPipeline failed: {error} (returns 0; the Java frontend \
             skips this pipeline)"
        ),
    );
    counter!("native.pipeline.compile_failed").inc();
}

/// Log a compute-pipeline create failure and count it; the contract is "return 0, do not throw".
fn report_compute_create_failure(reason: &str) {
    redstone_diag::log(
        Level::Error,
        format!(
            "[dx12-native] createComputePipeline FAILED: {reason} (returns 0; the Java frontend \
             falls back to CPU mesh generation / skips the compute pass)"
        ),
    );
    counter!("native.compute_pipeline.create_failed").inc();
}

/// Flatten one Java packed binding class into the W2 command layer's structured-buffer views.
///
/// The units are elements, not bytes: `offset * stride` is the byte offset and
/// `count * stride` the view length (`PIPELINE.md` §8). Every rejection names the class, the
/// index and the offending value so a Java packing bug is attributable from one log line.
fn compute_bindings<'a>(
    objects: &'a HandleTable<Object>,
    specs: &[ComputeDispatchBinding],
    class: &str,
) -> Result<Vec<ComputeBinding<'a>>, String> {
    let mut bindings = Vec::with_capacity(specs.len());
    for (index, spec) in specs.iter().enumerate() {
        let object = objects
            .get(spec.buffer)
            .map_err(|error| format!("{class}[{index}].buffer: {error}"))?;
        let buffer = as_buffer(object, spec.buffer)
            .map_err(|error| format!("{class}[{index}].buffer: {error}"))?;
        let offset = u64::try_from(spec.offset).map_err(|_| {
            format!(
                "{class}[{index}].offset is {} (a view starts at element >= 0)",
                spec.offset
            )
        })?;
        let count = u64::try_from(spec.count).map_err(|_| {
            format!(
                "{class}[{index}].count is {} (an element count must be >= 0)",
                spec.count
            )
        })?;
        if count == 0 {
            return Err(format!(
                "{class}[{index}].count is 0 (a structured view needs at least one element)"
            ));
        }
        let stride = u32::try_from(spec.stride)
            .ok()
            .and_then(|stride| StrideBytes::new(stride).ok())
            .ok_or_else(|| {
                format!(
                    "{class}[{index}].stride is {} (must be a positive byte stride)",
                    spec.stride
                )
            })?;
        bindings.push(ComputeBinding::new(buffer, offset, count, stride));
    }
    Ok(bindings)
}

pub(crate) fn require_encoder<'a>(
    encoders: &'a HandleTable<CommandEncoder>,
    objects: &HandleTable<Object>,
    handle: u64,
) -> Result<&'a CommandEncoder, BridgeError> {
    encoders
        .get(handle)
        .map_err(|error| encoder_lookup_error(objects, handle, error))
}

pub(crate) fn require_encoder_mut<'a>(
    encoders: &'a mut HandleTable<CommandEncoder>,
    objects: &HandleTable<Object>,
    handle: u64,
) -> Result<&'a mut CommandEncoder, BridgeError> {
    encoders
        .get_mut(handle)
        .map_err(|error| encoder_lookup_error(objects, handle, error))
}

pub(crate) fn as_buffer(object: &Object, handle: u64) -> Result<&Buffer, BridgeError> {
    match object {
        Object::Buffer(buffer) => Ok(buffer),
        other => Err(BridgeError::WrongKind {
            handle,
            expected: "buffer",
            actual: other.kind(),
        }),
    }
}

fn as_buffer_mut(object: &mut Object, handle: u64) -> Result<&mut Buffer, BridgeError> {
    match object {
        Object::Buffer(buffer) => Ok(buffer),
        other => Err(BridgeError::WrongKind {
            handle,
            expected: "buffer",
            actual: other.kind(),
        }),
    }
}

pub(crate) fn as_texture(object: &Object, handle: u64) -> Result<&Texture, BridgeError> {
    match object {
        Object::Texture(texture) => Ok(texture),
        other => Err(BridgeError::WrongKind {
            handle,
            expected: "texture",
            actual: other.kind(),
        }),
    }
}

/// The `(mutable staging buffer, texture)` pair one upload call needs.
fn buffer_and_texture_mut(
    objects: &mut HandleTable<Object>,
    buffer: u64,
    texture: u64,
) -> Result<(&mut Buffer, &Texture), BridgeError> {
    let (buffer_object, texture_object) = objects.get_mut_and_ref(buffer, texture)?;
    Ok((
        as_buffer_mut(buffer_object, buffer)?,
        as_texture(texture_object, texture)?,
    ))
}

/// The human-readable kind a `jlong` currently names, across both registries.
///
/// The surface exports take encoder and resource handles next to a surface handle, so a caller
/// that swaps two of them should see "a texture, not a command encoder" (or "a surface, not a
/// command encoder") instead of the less useful "not registered".
fn kind_of_handle(
    objects: &HandleTable<Object>,
    surfaces: &HandleTable<Surface>,
    handle: u64,
) -> Option<&'static str> {
    if let Ok(object) = objects.get(handle) {
        return Some(object.kind());
    }
    if surfaces.get(handle).is_ok() {
        return Some("surface");
    }
    None
}

/// Resolve a live surface handle, naming the actual kind when it is something else.
fn require_surface_mut<'a>(
    surfaces: &'a mut HandleTable<Surface>,
    objects: &HandleTable<Object>,
    encoders: &HandleTable<CommandEncoder>,
    handle: u64,
) -> Result<&'a mut Surface, BridgeError> {
    // Resolve the failure before taking the mutable borrow: a wrong-kind diagnosis needs the
    // shared tables, and a failed `get_mut` leaves the registry untouched.
    if let Err(error) = surfaces.get(handle) {
        if let Some(actual) = kind_of_handle(objects, surfaces, handle) {
            return Err(BridgeError::WrongKind {
                handle,
                expected: "surface",
                actual,
            });
        }
        if encoders.get(handle).is_ok() {
            return Err(BridgeError::WrongKind {
                handle,
                expected: "surface",
                actual: "command encoder",
            });
        }
        return Err(error);
    }
    surfaces.get_mut(handle)
}

/// The oracle's initial swapchain size: the window client rect, else 1x1
/// (`dx12_surface.cpp:432-441`). A minimized/zero-size client rect is not usable for
/// `CreateSwapChainForHwnd`, and the first `configure` resizes anyway.
fn client_size(hwnd: HWND) -> (u32, u32) {
    let mut rect = RECT::default();
    // SAFETY: `hwnd` was checked non-zero by `create_surface`; GetClientRect only writes `rect`
    // and does not retain it.
    if unsafe { GetClientRect(hwnd, &mut rect) }.is_ok() {
        let width = rect.right - rect.left;
        let height = rect.bottom - rect.top;
        if width > 0 && height > 0 {
            return (width as u32, height as u32);
        }
    }
    (1, 1)
}

/// A row pitch D3D12 accepts for a placed-footprint copy (`D3D12_TEXTURE_DATA_PITCH_ALIGNMENT`
/// is 256 bytes).
fn aligned_pitch(width: u32, bytes_per_texel: u32) -> Result<u32, BridgeError> {
    let row_bytes = u64::from(width)
        .checked_mul(u64::from(bytes_per_texel))
        .ok_or(BridgeError::Argument {
            message: format!("surface row width {width} overflows"),
        })?;
    let pitch = (row_bytes + 255) & !255;
    u32::try_from(pitch).map_err(|_| BridgeError::Argument {
        message: format!("surface row pitch {pitch} does not fit a u32"),
    })
}

/// One whole-back-buffer READBACK result, for the diagnostic sample and the GPU probes.
struct BackBufferReadback {
    /// The staged texel bytes, `pitch` bytes per row.
    bytes: Vec<u8>,
    /// Row pitch of `bytes` (256-byte aligned).
    pitch: u32,
    /// Back-buffer width in texels.
    width: u32,
    /// Back-buffer height in texels.
    height: u32,
    /// `R8G8B8A8_UNORM` or `R10G10B10A2_UNORM`.
    format: DXGI_FORMAT,
    /// The back-buffer index that was read.
    index: u32,
    /// The fence value the readback submission reached.
    fence: u64,
}

/// A 3x3 RGBA sample at the corners/centre, in the order the Java diagnostic expects.
///
/// The layout is `[r,g,b,a]` per texel, row-major, 36 ints. HDR10 texels are scaled from their
/// 10-bit channels; the PQ transfer function is **not** decoded here (the oracle's
/// `hdrDecodeTexelToSdr8` is the W5/W6 HDR presentation work), so an HDR sample is comparable
/// "black vs not black", not a colour-accurate SDR value.
///
/// This is deliberately the *diagnostic* contract, not a colour pipeline: the HDR10 present
/// itself writes PQ codes (`crate::blit`), and the GPU probe decodes them with
/// [`crate::blit::pq`] rather than changing this readback.
fn sample_back_buffer(
    bytes: &[u8],
    pitch: u32,
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
) -> [i32; 36] {
    let xs = [0, width / 2, width.saturating_sub(1)];
    let ys = [0, height / 2, height.saturating_sub(1)];
    let mut out = [0i32; 36];
    for (row, y) in ys.into_iter().enumerate() {
        for (column, x) in xs.into_iter().enumerate() {
            let offset = y as usize * pitch as usize + x as usize * 4;
            let Some(texel) = bytes.get(offset..offset + 4) else {
                continue;
            };
            let rgba = decode_texel(texel, format);
            let base = (row * 3 + column) * 4;
            out[base..base + 4].copy_from_slice(&rgba);
        }
    }
    out
}

/// Decode one 4-byte swapchain texel to 8-bit RGBA.
fn decode_texel(texel: &[u8], format: DXGI_FORMAT) -> [i32; 4] {
    if format == DXGI_FORMAT_R8G8B8A8_UNORM {
        return [
            i32::from(texel[0]),
            i32::from(texel[1]),
            i32::from(texel[2]),
            i32::from(texel[3]),
        ];
    }
    if format == DXGI_FORMAT_R10G10B10A2_UNORM {
        let value = u32::from_le_bytes([texel[0], texel[1], texel[2], texel[3]]);
        let channel = |bits: u32| -> i32 { ((bits * 255 + 511) / 1023) as i32 };
        return [
            channel(value & 0x3ff),
            channel((value >> 10) & 0x3ff),
            channel((value >> 20) & 0x3ff),
            (((value >> 30) & 0x3) * 255 / 3) as i32,
        ];
    }
    [0, 0, 0, 0]
}

/// The `dx12GetHdrStatus` line, assembled from an already-resolved config.
///
/// `surface` is `None` before the first `dx12CreateSurface`; otherwise it carries the surface's
/// **effective** swapchain format plus the result of one `IDXGIOutput6` probe. The wording is the
/// oracle's (`hdrStatusText`, `dx12_hdr.cpp:322-343`) with two additions this port made
/// necessary: the effective `fmt=`/`hdr=` pair (so a forced mode on an SDR panel cannot be
/// misread as active HDR10), and the reason the display was not probed instead of a silent
/// "not probed yet".
fn hdr_status_line(
    config: &HdrConfig,
    surface: Option<(SwapChainFormat, Result<HdrOutput, String>)>,
) -> String {
    if config.mode == HdrMode::Off {
        return "HDR: off (hdr=0)".to_owned();
    }
    let Some((format, detection)) = surface else {
        return format!(
            "HDR: mode={} ({}) | paperWhite={} nits | display not probed yet (no surface)",
            config.mode.ordinal(),
            config.mode.label(),
            config.paper_white_nits
        );
    };
    let fmt = format.dxgi().0;
    let hdr = u8::from(format.is_hdr());
    match detection {
        Ok(output) => format!(
            "HDR: mode={} {} | panel peak={:.0} nits min={:.3} | colourSpace={} ({}) | \
             paperWhite={} nits | fmt={fmt} hdr={hdr}",
            config.mode.ordinal(),
            if output.hdr_active {
                "ACTIVE"
            } else {
                "display is in SDR mode"
            },
            output.max_luminance,
            output.min_luminance,
            output.color_space,
            color_space_name(output.color_space),
            config.paper_white_nits
        ),
        Err(reason) => format!(
            "HDR: mode={} display not probed yet ({reason}) | paperWhite={} nits | \
             fmt={fmt} hdr={hdr}",
            config.mode.ordinal(),
            config.paper_white_nits
        ),
    }
}

/// One evidence line for the scaled-blit failure that fell back to the oracle's black clear.
///
/// The scaled path itself is implemented (`crate::blit`); this line only marks that the built
/// pipeline/recording could not be used, so a black frame from the fallback is attributable.
/// It fires once per process, like the other one-shot failure evidence lines.
fn warn_scaled_blit_fallback_once(reason: &str) {
    static WARNED: AtomicBool = AtomicBool::new(false);
    if WARNED.swap(true, Ordering::Relaxed) {
        return;
    }
    evidence(format!(
        "[dx12-blit] fullscreen scaled blit unavailable ({reason}); the acquired back buffer was \
         cleared instead. Without the sampling blit a render-resolution source cannot be \
         presented"
    ));
}

/// Count one skipped `hud_native` composite and log a new reason once.
///
/// The oracle kept `gHudCompositeFail` plus `gHudLastError` and printed only when the reason
/// changed (`dx12_surface.cpp:1708-1714`), because the GUI overlay is pushed every frame: an
/// unconditional line would flood the sink and a silent skip would hide a broken composite.
fn log_hud_skip(hud: &mut HudOverlayState, reason: &str) {
    if hud.note_skip(reason) {
        evidence(format!(
            "[dx12-hud] composite skipped: {reason} (the frame presents the world image only)"
        ));
    }
    counter!("native.surface.hud.skipped").inc();
}

/// Clamp one pushed `dx12SetHudOverlay` extent into `u32`.
///
/// The ABI's `int` width/height reach only the evidence line (the composite samples the whole
/// texture), so a negative value is clamped with one warning instead of throwing from a
/// per-frame `void` export whose Java caller never catches.
fn clamp_hud_extent(value: i32) -> u32 {
    match u32::try_from(value) {
        Ok(value) => value,
        Err(_) => {
            static WARNED: AtomicBool = AtomicBool::new(false);
            if !WARNED.swap(true, Ordering::Relaxed) {
                redstone_diag::log(
                    Level::Warn,
                    format!(
                        "[dx12-hud] dx12SetHudOverlay extent {value} is negative; clamped to 0 \
                         (the size is evidence only, the whole overlay texture is sampled)"
                    ),
                );
            }
            0
        }
    }
}

/// One evidence line proving the fullscreen scaled present ran (the `render_scale != 100` path).
///
/// The per-blit line stays at DEBUG (there are 60+ per second in world); this one-shot line is
/// what a non-verbose client run can grep for, exactly like [`first_render_pass_evidence`].
fn first_scaled_blit_evidence(
    surface: u64,
    index: u32,
    source: (u32, u32, i32),
    target: (u32, u32, i32),
) {
    static FIRST: AtomicBool = AtomicBool::new(false);
    if FIRST.swap(true, Ordering::Relaxed) {
        return;
    }
    evidence(format!(
        "[dx12-blit] fullscreen scaled blit ok handle=0x{surface:016X} idx={index} \
         src={}x{} fmt={} -> back buffer {}x{} fmt={} sampler=LinearClamp uv=top-left \
         (the hud_native overlay composites separately)",
        source.0, source.1, source.2, target.0, target.1, target.2
    ));
}

/// The one-shot line that marks the CPU tombstone backend (the crash-unblock evidence).
fn log_query_tombstone_once() {
    static LOGGED: AtomicBool = AtomicBool::new(false);
    if LOGGED.swap(true, Ordering::Relaxed) {
        return;
    }
    evidence("[dx12-native] query pool (W3 tombstone: timestamps return 0)");
}

/// The one-shot line that marks a real D3D12 timestamp heap.
fn log_query_real_once(summary: &str) {
    static LOGGED: AtomicBool = AtomicBool::new(false);
    if LOGGED.swap(true, Ordering::Relaxed) {
        return;
    }
    evidence(format!(
        "[dx12-native] query pool ({summary}): real D3D12 GPU timestamp values; \
         dx12GetTimestampNow stays a W3 tombstone (0)"
    ));
    counter!("native.query_pool.real").inc();
}

/// Log the first GPU readback failure once; every failure still returns zeros.
fn log_query_read_failure_once(error: &BridgeError) {
    counter!("native.query_pool.read_failed").inc();
    static LOGGED: AtomicBool = AtomicBool::new(false);
    if LOGGED.swap(true, Ordering::Relaxed) {
        return;
    }
    redstone_diag::log(
        Level::Warn,
        format!(
            "[dx12-native] query pool readback failed ({error}); returning zeros (the profiler \
             path must not abort a frame)"
        ),
    );
}

// ---------------------------------------------------------------------------
// Global access
// ---------------------------------------------------------------------------

fn bridge() -> &'static Mutex<Bridge> {
    BRIDGE.get_or_init(|| Mutex::new(Bridge::default()))
}

/// Run `f` with exclusive access to the process bridge.
///
/// A panic inside `f` poisons the mutex; diagnostics must survive a panic, so the guard is
/// recovered from the poison exactly like `redstone_diag`'s helper does.
pub(crate) fn with_bridge<T>(
    f: impl FnOnce(&mut Bridge) -> Result<T, BridgeError>,
) -> Result<T, BridgeError> {
    let mut guard: MutexGuard<'_, Bridge> = bridge()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    f(&mut guard)
}

/// Decode a `jlong` into the registry's `u64` handle space.
pub(crate) fn as_handle(raw: i64) -> u64 {
    raw as u64
}

// -- free functions consumed by the JNI layer ---------------------------------

/// `dx12CreateDevice`.
pub(crate) fn create_device() -> Result<String, BridgeError> {
    with_bridge(Bridge::create_device_probe)
}

/// `dx12GetCapabilities`.
pub(crate) fn capabilities() -> String {
    match with_bridge(|bridge| Ok(bridge.capabilities())) {
        Ok(line) => line,
        Err(_) => ZERO_CAPABILITIES.to_owned(),
    }
}

/// `dx12GetTimestampFrequency`.
pub(crate) fn timestamp_frequency() -> u64 {
    with_bridge(|bridge| Ok(bridge.timestamp_frequency())).unwrap_or_default()
}

// -- FSR4 (W5.1) --------------------------------------------------------------

/// `dx12Fsr4IsAvailable`: `false` on every failure path (missing DLL/symbol, no device, provider
/// error); the runtime's `[dx12-fsr] available=…` line carries the reason.
pub(crate) fn fsr4_is_available() -> bool {
    with_bridge(|bridge| Ok(bridge.fsr4_is_available())).unwrap_or(false)
}

/// `dx12Fsr4IsActive`: no context means `false`, whatever the config says.
pub(crate) fn fsr4_is_active() -> bool {
    with_bridge(|bridge| Ok(bridge.fsr4_is_active())).unwrap_or(false)
}

/// `dx12GetFsr4Status`: a non-empty line in every state (never throws).
pub(crate) fn fsr4_status() -> String {
    with_bridge(|bridge| Ok(bridge.fsr4_status()))
        .unwrap_or_else(|_| "FSR4: bridge unavailable".to_owned())
}

/// `dx12FfxSetProviderTuning`: store/clear a provider tuning override for the next context.
pub(crate) fn ffx_set_provider_tuning(effect: i32, key: i32, value: f32) {
    let _ = with_bridge(|bridge| {
        if let Err(error) = bridge.set_ffx_provider_tuning(effect, key, value) {
            evidence(format!(
                "[dx12-ffx] provider tuning rejected (effect={effect} key={key} value={value}): \
                 {error}"
            ));
        }
        Ok(())
    });
}

/// `dx12RtDenoiseConfigure`: push the Java Ray Regeneration config.
pub(crate) fn rt_denoise_configure(enabled: bool, signal: i32, penumbra_tenths: i32) {
    let _ = with_bridge(|bridge| {
        bridge.rt_denoise_set_config(enabled, signal, penumbra_tenths);
        Ok(())
    });
}

/// `dx12RtDenoiseStatus`: the runtime's one-line status (never empty, never a false "ready").
pub(crate) fn rt_denoise_status() -> String {
    with_bridge(|bridge| Ok(bridge.rt_denoise_status()))
        .unwrap_or_else(|_| "RayRegen: bridge unavailable".to_owned())
}

/// `dx12RtDenoiseSmokeTest`: run the offscreen synthetic denoiser probe on the session device.
pub(crate) fn rt_denoise_smoke_test() -> String {
    with_bridge(|bridge| Ok(bridge.rt_denoise_smoke_test()))
        .unwrap_or_else(|_| "RayRegen smoke: bridge unavailable".to_owned())
}

/// `dx12RtDenoiseDispatch`: record one live Ray Regeneration frame.
pub(crate) fn rt_denoise_dispatch(
    ctx: u64,
    visibility: u64,
    output: u64,
    camera: &[f32],
    width: i32,
    height: i32,
) -> bool {
    with_bridge(|bridge| {
        Ok(bridge.rt_denoise_dispatch(ctx, visibility, output, camera, width, height))
    })
    .unwrap_or(false)
}

/// `dx12RtDenoiseRadianceDispatch`: the radiance-mode variant of the live frame.
#[allow(clippy::too_many_arguments)]
pub(crate) fn rt_denoise_radiance_dispatch(
    ctx: u64,
    visibility: u64,
    radiance: u64,
    reference: u64,
    output: u64,
    camera: &[f32],
    width: i32,
    height: i32,
) -> bool {
    with_bridge(|bridge| {
        Ok(bridge.rt_denoise_radiance_dispatch(
            ctx, visibility, radiance, reference, output, camera, width, height,
        ))
    })
    .unwrap_or(false)
}

/// `dx12RtDenoiseRadianceStats`: blocking radiance-ring readback summary.
pub(crate) fn rt_denoise_radiance_stats() -> String {
    with_bridge(|bridge| Ok(bridge.rt_denoise_radiance_stats()))
        .unwrap_or_else(|_| "rt-radiance: bridge unavailable".to_owned())
}

// -- Radiance Caching (W5) ----------------------------------------------------

/// `dx12NrcConfigure`: store/clamp the Java push; no device, no context, no GPU work.
pub(crate) fn nrc_configure(config: NrcConfig) {
    let _ = with_bridge(|bridge| {
        bridge.nrc_set_config(config);
        Ok(())
    });
}

/// `dx12NrcPrewarm`: start the worker context create; `false` without a device or when disabled.
pub(crate) fn nrc_prewarm(width: i32, height: i32) -> bool {
    with_bridge(|bridge| Ok(bridge.nrc_prewarm(width, height))).unwrap_or(false)
}

/// `dx12NrcEnsure`: allocate the provider buffers + bind the contract; `false` while compiling.
pub(crate) fn nrc_ensure(width: i32, height: i32) -> bool {
    with_bridge(|bridge| Ok(bridge.nrc_ensure(width, height))).unwrap_or(false)
}

/// `dx12NrcStatus`: one line, never a false "ready" (the frame path is explicitly deferred).
pub(crate) fn nrc_status() -> String {
    with_bridge(|bridge| Ok(bridge.nrc_status()))
        .unwrap_or_else(|_| "NrcCache: bridge unavailable".to_owned())
}

/// `dx12NrcShutdown`: drain the device, destroy the context, keep the signed DLLs loaded.
pub(crate) fn nrc_shutdown() {
    let _ = with_bridge(|bridge| {
        bridge.nrc_shutdown();
        Ok(())
    });
}

/// `dx12NrcFrame`: record one live NRC frame on the caller's list; `false` on any failure.
#[allow(clippy::too_many_arguments)]
pub(crate) fn nrc_frame(
    ctx: u64,
    depth_view: u64,
    prediction: u64,
    composite: u64,
    scene_color: u64,
    camera: &[f32],
    width: i32,
    height: i32,
) -> bool {
    with_bridge(|bridge| {
        Ok(bridge.nrc_frame(
            ctx,
            depth_view,
            prediction,
            composite,
            scene_color,
            camera,
            width,
            height,
        ))
    })
    .unwrap_or(false)
}

/// `dx12NrcDiag`: the non-blocking 33-float diagnostic array, `None` before the first readback.
pub(crate) fn nrc_diag() -> Option<[f32; 33]> {
    with_bridge(|bridge| Ok(bridge.nrc_diag())).unwrap_or(None)
}

/// `dx12NrcIndirectGain`: the config gain.
pub(crate) fn nrc_indirect_gain() -> f32 {
    with_bridge(|bridge| Ok(bridge.nrc_indirect_gain())).unwrap_or(0.0)
}

/// `dx12Fsr4SetConfig`: store/clamp the Java config; the runtime logs changes.
pub(crate) fn fsr4_set_config(enabled: bool, quality: i32) {
    let _ = with_bridge(|bridge| {
        bridge.fsr4_set_config(enabled, quality);
        Ok(())
    });
}

/// `dx12Fsr4SetPresentInputs`: record the Java push (no GPU work yet).
pub(crate) fn fsr4_set_present_inputs(depth: u64, motion_vectors: u64, width: i32, height: i32) {
    let _ = with_bridge(|bridge| {
        bridge.fsr4_set_present_inputs(depth, motion_vectors, width, height);
        Ok(())
    });
}

/// `dx12Fsr4Present`: always `false` until the present-path handoff lands; one evidence line.
#[allow(clippy::too_many_arguments)]
pub(crate) fn fsr4_present(
    ctx: u64,
    surface: u64,
    color: u64,
    depth: u64,
    motion_vectors: u64,
    width: i32,
    height: i32,
) -> bool {
    // The worker owns the frame's command list once the async path accepted it, so a present-path
    // FSR4 dispatch would record into a list that may already be closing/executing. The oracle
    // skips the same handoff (`jni_bridge_p5.cpp:288-297`: `gAsyncOwnsPresent || gAsyncRenderCtx`).
    if crate::async_render::owns_present(surface) {
        static SKIP_LOGGED: AtomicBool = AtomicBool::new(false);
        if !SKIP_LOGGED.swap(true, Ordering::Relaxed) {
            evidence(
                "[dx12-fsr] present-path skipped: the async render worker owns this frame's \
                 present",
            );
        }
        return false;
    }
    with_bridge(|bridge| {
        Ok(bridge.fsr4_present(ctx, surface, color, depth, motion_vectors, width, height))
    })
    .unwrap_or(false)
}

// -- Frame Generation (W5.3) --------------------------------------------------

/// `dx12SetAmdFgConfig`: store the Java latch; probe the provider when a device already exists.
pub(crate) fn amd_fg_set_config(enabled: bool) {
    let _ = with_bridge(|bridge| {
        bridge.amd_fg_set_config(enabled);
        Ok(())
    });
}

/// `dx12SetAmdFgInterpGatePx`: the config latch the motion gate reads (env override at use).
pub(crate) fn amd_fg_set_interp_gate_px(px: i32) {
    let _ = with_bridge(|bridge| {
        bridge.amd_fg_set_interp_gate_px(px);
        Ok(())
    });
}

/// `dx12SetFrameGenParams`: record the legacy push; AMD FG supersedes it.
pub(crate) fn amd_fg_set_legacy_params(mode: i32, weight: f32) {
    let _ = with_bridge(|bridge| {
        bridge.amd_fg_set_legacy_params(mode, weight);
        Ok(())
    });
}

/// `dx12AmdFgIsActive`: `false` until a live FI swapchain and FG context exist.
pub(crate) fn amd_fg_is_active() -> bool {
    with_bridge(|bridge| Ok(bridge.amd_fg_is_active())).unwrap_or(false)
}

/// `dx12AmdFgReset`: ask the next prepare to reset the FG history.
pub(crate) fn amd_fg_reset() {
    let _ = with_bridge(|bridge| {
        bridge.amd_fg_reset();
        Ok(())
    });
}

/// `dx12GetAmdFgStatus`: one non-empty line in every state (never throws).
pub(crate) fn amd_fg_status() -> String {
    with_bridge(|bridge| Ok(bridge.amd_fg_status()))
        .unwrap_or_else(|_| "AMD FG: bridge unavailable".to_owned())
}

/// `dx12SetUpscaleParams`: record the blit upscale push (CAS is applied by the sampled present).
pub(crate) fn set_upscale_params(mode: i32, sharpness: f32) {
    let _ = with_bridge(|bridge| {
        bridge.set_upscale_params(mode, sharpness);
        Ok(())
    });
}

/// `dx12SetHdrConfig`: store Java's HDR10 push (before surface creation) and apply it to live
/// surfaces.
pub(crate) fn set_hdr_config(mode: i32, paper_white_nits: i32) {
    let _ = with_bridge(|bridge| {
        bridge.set_hdr_config(mode, paper_white_nits);
        Ok(())
    });
}

/// `dx12GetHdrStatus`: one non-empty line in every state (never throws).
pub(crate) fn hdr_status_text() -> String {
    with_bridge(|bridge| Ok(bridge.hdr_status_text()))
        .unwrap_or_else(|_| "HDR: bridge unavailable".to_owned())
}

/// `dx12DlssBeginFrame` (ABI v1 name; neutral frame-capture semantics).
pub(crate) fn dlss_begin_frame(active: bool, not_rendering_game_frames: bool) {
    let _ = with_bridge(|bridge| {
        bridge.dlss_begin_frame(active, not_rendering_game_frames);
        Ok(())
    });
}

/// `dx12DlssCaptureFrame`: one shared depth/MV capture on the caller's open list.
pub(crate) fn dlss_capture_frame(ctx: u64, surface: u64, depth: u64, data: &[f32]) -> bool {
    with_bridge(|bridge| Ok(bridge.dlss_capture_frame(ctx, surface, depth, data))).unwrap_or(false)
}

/// `dx12DlssReset`: clear capture + FSR temporal history.
pub(crate) fn dlss_reset() {
    let _ = with_bridge(|bridge| {
        bridge.dlss_reset();
        Ok(())
    });
}

/// `dx12RunDxrSmokeTest`: the W4 DXR smoke path, rendered as the one line Java logs.
///
/// Never throws and never returns an empty string: every outcome is a `DXR smoke: …` line, so
/// the browser-visible log is the mechanism evidence even when the path cannot run.
pub(crate) fn dxr_smoke_test() -> String {
    with_bridge(|bridge| Ok(bridge.run_dxr_smoke()))
        .unwrap_or_else(|error| format!("DXR smoke: FAIL session access failed: {error}"))
}

// -- RT scene (W4.1) ----------------------------------------------------------

/// `dx12RtUpdateSection`: decode one packed section into the session's RT scene.
pub(crate) fn rt_update_section(upload: SectionUpload<'_>) -> Result<bool, BridgeError> {
    with_bridge(|bridge| bridge.rt_update_section(upload))
}

/// `dx12RtRemoveSection`: remove every layer of a section node.
pub(crate) fn rt_remove_section(node: i64) -> Result<bool, BridgeError> {
    with_bridge(|bridge| bridge.rt_remove_section(node))
}

/// `dx12RtClearScene`: clear the whole RT scene.
pub(crate) fn rt_clear_scene() -> Result<(), BridgeError> {
    with_bridge(|bridge| bridge.rt_clear_scene())
}

/// `dx12RtBuildScene`: record the frame's BLAS/TLAS builds on the encoder's open list.
pub(crate) fn rt_build_scene(ctx: u64) -> Result<bool, BridgeError> {
    with_bridge(|bridge| bridge.rt_build_scene(ctx))
}

/// `dx12RtStats`: the scene statistics line.
pub(crate) fn rt_stats() -> String {
    with_bridge(|bridge| Ok(bridge.rt_stats()))
        .unwrap_or_else(|_| "sections=0 built=0 tris=0 tlas=no".to_owned())
}

/// `dx12GpuTimingPoll`: completed opt-in GPU pass timings since the previous call.
///
/// The text is the `gpuTiming v1` format documented in `renderer/docs/GPU-TIMESTAMPS.md`; a
/// missing, uninitialised or timing-disabled session returns the one-line `enabled=0` report.
pub(crate) fn gpu_timing_poll() -> String {
    with_bridge(|bridge| Ok(bridge.gpu_timing_poll_text()))
        .unwrap_or_else(|_| redstone_gpu::TIMING_DISABLED_REPORT.to_owned())
}

/// `dx12GpuTimingScope`: begin/end an opt-in GPU timestamp span for a Java-emitted render pass.
///
/// `scope` is the numeric selector shared with the `Dx12Native.GPU_TIMING_SCOPE_WORLD_*`
/// constants (`1` = `world_raster`, `2`..=`8` = the appended world frame-graph passes). Unknown
/// selectors and a missing/disabled session are no-ops.
pub(crate) fn gpu_timing_scope(handle: u64, scope: u32, begin: bool) {
    let _ = with_bridge(|bridge| {
        bridge.gpu_timing_scope(handle, scope, begin);
        Ok(())
    });
}

/// `dx12RtSetSunCone`: the Java-side `rt_sun_angle` / `rt_samples` values.
pub(crate) fn rt_set_sun_cone(angle_deg: f32, samples: i32) -> Result<(), BridgeError> {
    with_bridge(|bridge| bridge.rt_set_sun_cone(angle_deg, samples))
}

/// `dx12RtSetBuiltinMode`: the driver's "no shader pack" latch.
pub(crate) fn rt_set_builtin_mode(enabled: bool) -> Result<(), BridgeError> {
    with_bridge(|bridge| bridge.rt_set_builtin_mode(enabled))
}

/// `dx12RtEnsurePipeline`: build (or rebuild) the authored sun-cone mask pipeline.
pub(crate) fn rt_ensure_pipeline() -> Result<bool, BridgeError> {
    with_bridge(|bridge| bridge.rt_ensure_pipeline())
}

/// `dx12RtDispatch`: record the mask dispatch on the encoder's list.
#[allow(clippy::too_many_arguments)]
pub(crate) fn rt_dispatch(
    ctx: u64,
    depth_view: u64,
    out_texture: u64,
    uniform_buffer: u64,
    uniform_offset: u32,
    width: u32,
    height: u32,
) -> Result<bool, BridgeError> {
    with_bridge(|bridge| {
        bridge.rt_dispatch(
            ctx,
            depth_view,
            out_texture,
            uniform_buffer,
            uniform_offset,
            width,
            height,
        )
    })
}

/// `dx12RtMaskStats`: one-shot mask readback (summary line, or `None` when unavailable).
pub(crate) fn rt_mask_stats(
    texture: u64,
    tag: &str,
    label: &str,
) -> Result<Option<String>, BridgeError> {
    with_bridge(|bridge| bridge.rt_mask_stats(texture, tag, label))
}

/// `dx12RtGlassMask`: coverage of the collected glass triangles (`-1` bad input).
pub(crate) fn rt_glass_mask(view_proj: [f32; 16], width: i32, height: i32) -> i32 {
    with_bridge(|bridge| Ok(bridge.rt_glass_mask(&view_proj, width, height))).unwrap_or(-1)
}

/// `dx12RtxMaterialsSet`: block table + LabPBR flags.
pub(crate) fn rt_materials_set(
    block_ids: &[i32],
    rgb: &[f32],
    flags: &[i32],
) -> Result<(), BridgeError> {
    with_bridge(|bridge| bridge.materials_set(block_ids, rgb, flags))
}

/// `dx12RtxMaterialsCount`: block-table rows.
pub(crate) fn rt_materials_count() -> i32 {
    with_bridge(|bridge| Ok(bridge.materials_count())).unwrap_or(0)
}

/// `dx12RtSectionMaterials`: one node's 16³ block-id grid.
pub(crate) fn rt_section_materials(node: i64, ids: &[i32]) -> Result<(), BridgeError> {
    with_bridge(|bridge| bridge.section_materials(node, ids))
}

/// `dx12RtMaterialSections`: nodes with a grid.
pub(crate) fn rt_material_sections() -> i32 {
    with_bridge(|bridge| Ok(bridge.material_sections())).unwrap_or(0)
}

/// `dx12RtMaterialAt`: block id at a world block position.
pub(crate) fn rt_material_at(x: i32, y: i32, z: i32) -> i32 {
    with_bridge(|bridge| Ok(bridge.material_at(x, y, z))).unwrap_or(0)
}

/// `dx12RtxMaterialAlbedoAt`: `[r,g,b,found]` at a world block position.
pub(crate) fn rt_material_albedo_at(x: i32, y: i32, z: i32) -> [f32; 4] {
    with_bridge(|bridge| Ok(bridge.material_albedo_at(x, y, z))).unwrap_or([0.0; 4])
}

/// `dx12RtxLightsConfigure`: block-light switch + cap.
pub(crate) fn rtx_lights_configure(enabled: bool, max: i32) -> Result<(), BridgeError> {
    with_bridge(|bridge| bridge.lights_configure(enabled, max))
}

/// `dx12RtxLightsSet`: replace the packed 8-float light records.
pub(crate) fn rtx_lights_set(count: i32, packed: &[f32]) -> Result<(), BridgeError> {
    with_bridge(|bridge| bridge.lights_set(count, packed))
}

/// `dx12RtxLightsCount`: stored lights (0 when off).
pub(crate) fn rtx_lights_count() -> i32 {
    with_bridge(|bridge| Ok(bridge.lights_count())).unwrap_or(0)
}

/// `dx12RtGbufferConfigure`: driver-managed G-buffer enable latch.
pub(crate) fn rt_gbuffer_configure(enabled: bool) -> Result<(), BridgeError> {
    with_bridge(|bridge| bridge.gbuffer_configure(enabled))
}

/// `dx12RtGbufferFrame`: record this frame's guide dispatch on the encoder's list.
#[allow(clippy::too_many_arguments)]
pub(crate) fn rt_gbuffer_frame(
    ctx: u64,
    colour: u64,
    visibility: u64,
    water_mask: u64,
    camera: &[f32],
    width: u32,
    height: u32,
) -> Result<bool, BridgeError> {
    with_bridge(|bridge| {
        bridge.gbuffer_frame(ctx, colour, visibility, water_mask, camera, width, height)
    })
}

/// `dx12RtGbufferStatus`: status/provenance + the one-shot guide readback when due.
pub(crate) fn rt_gbuffer_status() -> String {
    with_bridge(|bridge| Ok(bridge.gbuffer_status())).unwrap_or_else(|_| {
        "gbuffer enabled=0 frames=0 fail=0 0x0 water=absent | gbuffer: bridge unavailable"
            .to_owned()
    })
}

/// `dx12RtHandDenoiseConfigure`: enabled + strength percentage.
pub(crate) fn rt_hand_denoise_configure(
    enabled: bool,
    strength_percent: i32,
) -> Result<(), BridgeError> {
    with_bridge(|bridge| bridge.hand_configure(enabled, strength_percent))
}

/// `dx12RtHandDenoiseDispatch`: record the two-pass hand denoise on the encoder's list.
pub(crate) fn rt_hand_denoise_dispatch(
    ctx: u64,
    visibility: u64,
    output: u64,
    camera: &[f32],
    width: u32,
    height: u32,
) -> Result<bool, BridgeError> {
    with_bridge(|bridge| bridge.hand_dispatch(ctx, visibility, output, camera, width, height))
}

/// `dx12RtHandDenoiseStatus`: enabled/strength/radius/blend/frames/resets/size.
pub(crate) fn rt_hand_denoise_status() -> String {
    with_bridge(|bridge| Ok(bridge.hand_status())).unwrap_or_else(|_| {
        "hand denoise enabled=0 strength=0.00 radius=1 (3x3) blend=0.00 frames=0 resets=0 \
         size=0x0 | hand denoise: bridge unavailable"
            .to_owned()
    })
}

/// `dx12RtxLightingConfigure`: 0 = legacy mask, 1 = RTGI radiance mode.
pub(crate) fn rt_set_lighting_mode(enabled: bool) -> Result<(), BridgeError> {
    with_bridge(|bridge| bridge.rt_set_lighting_mode(enabled))
}

/// `dx12RtDispatchRadiance`: record the radiance pass on the encoder's list.
#[allow(clippy::too_many_arguments)]
pub(crate) fn rt_dispatch_radiance(
    ctx: u64,
    depth_view: u64,
    radiance_texture: u64,
    reference_texture: u64,
    uniform_buffer: u64,
    uniform_offset: u32,
    width: u32,
    height: u32,
    camera_x: f32,
    camera_y: f32,
    camera_z: f32,
) -> Result<bool, BridgeError> {
    with_bridge(|bridge| {
        bridge.rt_dispatch_radiance(
            ctx,
            depth_view,
            radiance_texture,
            reference_texture,
            uniform_buffer,
            uniform_offset,
            width,
            height,
            camera_x,
            camera_y,
            camera_z,
        )
    })
}

/// `dx12RtRadianceStats`: five-band readback of an RGBA16F target.
pub(crate) fn rt_radiance_stats(
    texture: u64,
    tag: &str,
    label: &str,
) -> Result<Option<String>, BridgeError> {
    with_bridge(|bridge| {
        bridge.rt_band_stats(texture, tag, label, "[rt-lighting] radiance band stats")
    })
}

/// `dx12RtDispatchReflections`: record the water-reflection pass on the encoder's list.
#[allow(clippy::too_many_arguments)]
pub(crate) fn rt_dispatch_reflections(
    ctx: u64,
    depth_view: u64,
    output_texture: u64,
    scene_color_view: u64,
    uniform_buffer: u64,
    uniform_offset: u32,
    width: u32,
    height: u32,
    camera_x: f32,
    camera_y: f32,
    camera_z: f32,
) -> Result<bool, BridgeError> {
    with_bridge(|bridge| {
        bridge.rt_dispatch_reflections(
            ctx,
            depth_view,
            output_texture,
            scene_color_view,
            uniform_buffer,
            uniform_offset,
            width,
            height,
            camera_x,
            camera_y,
            camera_z,
        )
    })
}

/// Resolved block-atlas view for one path-trace dispatch: the persistent SRV's CPU-readable
/// mirror plus its dimensions/format for the one-shot binding evidence line.
#[derive(Clone, Copy)]
struct PathTraceAtlasBinding {
    srv: redstone_rt::path_trace::PathTraceAtlasSrv,
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
}

/// Resolve a Java `Dx12GpuTextureView` handle to its persistent texture SRV copy source.
///
/// `Dx12GpuTextureView.handle()` is the native `Object::TextureView` registry handle, not a raw
/// `D3D12_CPU_DESCRIPTOR_HANDLE`. Only a live SRV in the session view heap (whose CPU mirror is
/// a legal `CopyDescriptorsSimple` source) resolves; anything else is `None` (fallback).
fn resolve_path_trace_atlas(
    objects: &HandleTable<Object>,
    handle: u64,
) -> Option<PathTraceAtlasBinding> {
    if handle == 0 {
        return None;
    }
    let object = objects.get(handle).ok()?;
    let Object::TextureView { view, texture } = object else {
        return None;
    };
    if view.kind() != redstone_gpu::ViewKind::Srv {
        return None;
    }
    let descriptor = view.copy_source()?;
    let Object::Texture(source) = objects.get(*texture).ok()? else {
        return None;
    };
    let description = source.description();
    Some(PathTraceAtlasBinding {
        srv: redstone_rt::path_trace::PathTraceAtlasSrv::new(descriptor, view.format()),
        width: description.width(),
        height: description.height(),
        format: view.format(),
    })
}

/// Validate the source/destination pair for `dx12RtPathTraceGuideCopy`. The pipeline-owned
/// dedicated guide is RGBA8_UNORM (`GpuFormat` ordinal 6) at the path-trace render size; the
/// Java preview target must be a same-size RGBA8_UNORM texture. Returns the copy extent or an
/// error message (the caller logs it and keeps the legacy in-band alpha fallback).
fn path_trace_guide_copy_extent(
    source_width: u32,
    source_height: u32,
    source_format: u32,
    destination_width: u32,
    destination_height: u32,
    destination_format: u32,
) -> Result<(u32, u32), String> {
    const RGBA8_UNORM_ORDINAL: u32 = 6;
    if source_width == 0 || source_height == 0 {
        return Err(format!(
            "dedicated guide extents {source_width}x{source_height} are empty"
        ));
    }
    if source_format != RGBA8_UNORM_ORDINAL {
        return Err(format!(
            "dedicated guide format ordinal {source_format} is not RGBA8_UNORM"
        ));
    }
    if destination_format != RGBA8_UNORM_ORDINAL
        || destination_width != source_width
        || destination_height != source_height
    {
        return Err(format!(
            "preview guide target {destination_width}x{destination_height} \
             fmt={destination_format} does not match the dedicated guide \
             {source_width}x{source_height} RGBA8_UNORM"
        ));
    }
    Ok((source_width, source_height))
}

/// Validate the source/destination pair for `dx12RtPathTraceEmissionCopy`. The pipeline-owned
/// additive primary-emission channel is RGBA16F (`GpuFormat` ordinal 43) at the path-trace render
/// size; the Java preview target must be a same-size RGBA16F texture. Returns the copy extent or
/// an error message (the caller logs it and disables the emission addition for that frame).
fn path_trace_emission_copy_extent(
    source_width: u32,
    source_height: u32,
    source_format: u32,
    destination_width: u32,
    destination_height: u32,
    destination_format: u32,
) -> Result<(u32, u32), String> {
    const RGBA16F_ORDINAL: u32 = 43;
    if source_width == 0 || source_height == 0 {
        return Err(format!(
            "primary emission extents {source_width}x{source_height} are empty"
        ));
    }
    if source_format != RGBA16F_ORDINAL {
        return Err(format!(
            "primary emission format ordinal {source_format} is not RGBA16F"
        ));
    }
    if destination_format != RGBA16F_ORDINAL
        || destination_width != source_width
        || destination_height != source_height
    {
        return Err(format!(
            "preview emission target {destination_width}x{destination_height} \
             fmt={destination_format} does not match the primary emission \
             {source_width}x{source_height} RGBA16F"
        ));
    }
    Ok((source_width, source_height))
}

/// Validate the source/destination pair for `dx12RtPathTraceSpecularGuideCopy`. The
/// pipeline-owned `u9` specular-albedo guide is RGBA16F (`GpuFormat` ordinal 43) at the
/// path-trace render size; the Java preview target must be a same-size RGBA16F texture. Returns
/// the copy extent or an error message (the caller logs it and keeps the scalar u6 F0).
fn path_trace_specular_guide_copy_extent(
    source_width: u32,
    source_height: u32,
    source_format: u32,
    destination_width: u32,
    destination_height: u32,
    destination_format: u32,
) -> Result<(u32, u32), String> {
    const RGBA16F_ORDINAL: u32 = 43;
    if source_width == 0 || source_height == 0 {
        return Err(format!(
            "specular F0 guide extents {source_width}x{source_height} are empty"
        ));
    }
    if source_format != RGBA16F_ORDINAL {
        return Err(format!(
            "specular F0 guide format ordinal {source_format} is not RGBA16F"
        ));
    }
    if destination_format != RGBA16F_ORDINAL
        || destination_width != source_width
        || destination_height != source_height
    {
        return Err(format!(
            "preview specular F0 target {destination_width}x{destination_height} \
             fmt={destination_format} does not match the specular F0 guide \
             {source_width}x{source_height} RGBA16F"
        ));
    }
    Ok((source_width, source_height))
}

/// `dx12RtPathTraceSpecularGuideCopy`: copy the pipeline-owned `u9` full-RGB specular-albedo
/// guide (RGBA16F sqrt F0) into the Java preview pass's own RGBA16F target on the encoder's open
/// command list. Returns `false` when the guide does not exist or the copy was not recorded; the
/// Java preview then keeps the scalar 7-bit F0 from u6 / the legacy alphas for that frame.
pub(crate) fn rt_path_trace_copy_specular_guide(
    ctx: u64,
    specular_texture: u64,
) -> Result<bool, BridgeError> {
    with_bridge(|bridge| bridge.rt_path_trace_copy_specular_guide(ctx, specular_texture))
}

/// `dx12RtPathTraceGuideCopy`: copy the pipeline-owned dedicated first-bounce guide (`u6`) into
/// the Java preview pass's own RGBA8_UNORM target on the encoder's open command list. Returns
/// `false` when no dedicated guide exists or the copy was not recorded; the Java composite then
/// keeps its legacy in-band alpha decoding for that frame.
pub(crate) fn rt_path_trace_copy_guide(ctx: u64, guide_texture: u64) -> Result<bool, BridgeError> {
    with_bridge(|bridge| bridge.rt_path_trace_copy_guide(ctx, guide_texture))
}

/// `dx12RtPathTraceEmissionCopy`: copy the pipeline-owned additive primary-emission channel
/// (`u10`, RGBA16F) into the Java preview pass's own RGBA16F target on the encoder's open command
/// list. Returns `false` when the channel does not exist or the copy was not recorded; the Java
/// preview then disables emission addition for that frame while keeping the existing radiance.
pub(crate) fn rt_path_trace_copy_emission(
    ctx: u64,
    emission_texture: u64,
) -> Result<bool, BridgeError> {
    with_bridge(|bridge| bridge.rt_path_trace_copy_emission(ctx, emission_texture))
}

/// `dx12RtPathTraceSetAtlasSrv`: remember the Java block-atlas `Dx12GpuTextureView` handle for
/// the opt-in path tracer (0 = unavailable). Consumed by the next `dx12RtDispatchPathTrace`.
pub(crate) fn rt_path_trace_set_atlas_srv(view_handle: u64) -> Result<(), BridgeError> {
    with_bridge(|bridge| bridge.rt_path_trace_set_atlas_srv(view_handle))
}

/// `dx12RtPathTraceSetLabPbrAtlases`: queue rebuilt LabPBR `_s`/`_n` sidecar atlas bytes for the
/// opt-in path tracer (empty arrays clear the binding and keep the block-average fallback).
pub(crate) fn rt_path_trace_set_labpbr_atlases(
    width: u32,
    height: u32,
    specular: Vec<u8>,
    normal: Vec<u8>,
) -> Result<(), BridgeError> {
    with_bridge(|bridge| bridge.rt_path_trace_set_labpbr_atlases(width, height, specular, normal))
}

/// `dx12RtPathTraceSetEntityBoxes`: scoped dynamic entity/particle proxy upload (opt-in only).
pub(crate) fn rt_path_trace_set_entity_boxes(boxes: &[f32]) -> Result<(), BridgeError> {
    with_bridge(|bridge| bridge.rt_path_trace_set_entity_boxes(boxes.to_vec()))
}

/// `dx12RtDispatchPathTrace`: record the opt-in path-tracing prototype on the encoder's list.
#[allow(clippy::too_many_arguments)]
pub(crate) fn rt_dispatch_path_trace(
    ctx: u64,
    direct_diffuse_texture: u64,
    indirect_diffuse_texture: u64,
    direct_specular_texture: u64,
    indirect_specular_texture: u64,
    uniform_buffer: u64,
    uniform_offset: u32,
    width: u32,
    height: u32,
    camera_x: f32,
    camera_y: f32,
    camera_z: f32,
) -> Result<bool, BridgeError> {
    with_bridge(|bridge| {
        bridge.rt_dispatch_path_trace(
            ctx,
            direct_diffuse_texture,
            indirect_diffuse_texture,
            direct_specular_texture,
            indirect_specular_texture,
            uniform_buffer,
            uniform_offset,
            width,
            height,
            camera_x,
            camera_y,
            camera_z,
        )
    })
}

/// `dx12RtReflectionStats`: five-band readback of the reflection target.
pub(crate) fn rt_reflection_stats(
    texture: u64,
    tag: &str,
    label: &str,
) -> Result<Option<String>, BridgeError> {
    with_bridge(|bridge| bridge.rt_band_stats(texture, tag, label, "[rt-reflection] band stats"))
}

// -- timestamp query pools ----------------------------------------------------

/// `dx12CreateQueryPool`: a generation-checked pool handle (real heap or tombstone).
pub(crate) fn create_query_pool(size: i32) -> Result<u64, BridgeError> {
    with_bridge(|bridge| bridge.create_query_pool(size))
}

/// `dx12DestroyQueryPool`. Best-effort like the other destroy exports: an unknown/stale handle is
/// a warning, never a throw (Java's `close()` path).
pub(crate) fn destroy_query_pool(handle: u64) {
    if handle == 0 {
        return;
    }
    match with_bridge(|bridge| bridge.destroy_query_pool(handle)) {
        Ok(()) => {}
        Err(error) if error.is_handle_noise() => redstone_diag::log(
            Level::Warn,
            format!("[dx12-native] dx12DestroyQueryPool ignored: {error}"),
        ),
        Err(error) => redstone_diag::log(
            Level::Error,
            format!("[dx12-native] dx12DestroyQueryPool failed: {error}"),
        ),
    }
}

/// `dx12WriteTimestamp`: record the GPU timestamp (real pool) or count it (tombstone).
pub(crate) fn write_timestamp(ctx: u64, pool: u64, index: i32) -> Result<(), BridgeError> {
    with_bridge(|bridge| bridge.write_timestamp(ctx, pool, index))
}

/// `dx12ReadQueryValue`: one timestamp, `0` for a tombstone/no-op path.
pub(crate) fn read_query_value(pool: u64, index: i32) -> Result<i64, BridgeError> {
    with_bridge(|bridge| bridge.read_query_value(pool, index))
}

/// `dx12ReadQueryValues`: a timestamp range, zeros when the pool is a tombstone.
pub(crate) fn read_query_values(
    pool: u64,
    start: i32,
    count: i32,
) -> Result<Vec<i64>, BridgeError> {
    with_bridge(|bridge| bridge.read_query_values(pool, start, count))
}

/// `dx12GetTimestampNow`: the W3 tombstone (`0`).
///
/// The oracle ran a one-shot query on a temporary heap. That is a real GPU submission on a debug
/// path; W2 has no query API to make it a no-temporary-heap operation, and the only consumer is
/// `Dx12Device.getTimestampCalibrationOffset` (which then sees `gpuNanos = 0`, the documented
/// fallback). The query-pool exports themselves are real when a heap is available.
pub(crate) fn timestamp_now() -> i64 {
    counter!("native.query_pool.timestamp_now").inc();
    static LOGGED: AtomicBool = AtomicBool::new(false);
    if !LOGGED.swap(true, Ordering::Relaxed) {
        evidence(
            "[dx12-native] getTimestampNow (W3 tombstone: returns 0; query-pool timestamps are \
             real D3D12 values when a heap is available)",
        );
    }
    0
}

/// `dx12CreateTexture`.
pub(crate) fn create_texture(
    usage: i32,
    format: i32,
    width: i32,
    height: i32,
    depth_or_layers: i32,
    mip_levels: i32,
) -> Result<u64, BridgeError> {
    with_bridge(|bridge| {
        bridge.create_texture(usage, format, width, height, depth_or_layers, mip_levels)
    })
}

/// `dx12CreateBuffer`.
pub(crate) fn create_buffer(usage: i32, size: i64) -> Result<u64, BridgeError> {
    with_bridge(|bridge| bridge.create_buffer(usage, size))
}

/// `dx12CreateSampler`.
pub(crate) fn create_sampler(
    address_u: i32,
    address_v: i32,
    min_filter: i32,
    mag_filter: i32,
    max_anisotropy: i32,
    max_lod: f32,
) -> Result<u64, BridgeError> {
    with_bridge(|bridge| {
        bridge.create_sampler(
            address_u,
            address_v,
            min_filter,
            mag_filter,
            max_anisotropy,
            max_lod,
        )
    })
}

/// `dx12CreateTextureView`.
pub(crate) fn create_texture_view(
    texture: u64,
    base_mip: i32,
    mip_levels: i32,
) -> Result<u64, BridgeError> {
    with_bridge(|bridge| bridge.create_texture_view(texture, base_mip, mip_levels))
}

// -- command encoders --------------------------------------------------------

/// `dx12CreateCommandEncoder`.
pub(crate) fn create_command_encoder() -> Result<u64, BridgeError> {
    with_bridge(Bridge::create_command_encoder)
}

/// `dx12DestroyCommandEncoder`. Best-effort: Java's `close()` calls it on cleanup paths, so an
/// unknown/stale handle is a warning and a failed fence wait is logged, never thrown.
pub(crate) fn destroy_command_encoder(handle: u64) {
    if handle == 0 {
        return;
    }
    // The async worker submits this context off the render thread. Destroying it while a frame
    // is still in flight would hand the worker a freed registry slot; abandon that one frame and
    // wait the worker out first (the oracle's Java side settles before closing, but a context can
    // also die without that settle; the bridge must not rely on it).
    crate::async_render::quiesce_if_ctx(handle);
    match with_bridge(|bridge| bridge.destroy_command_encoder(handle)) {
        Ok(()) => {}
        Err(error) if error.is_handle_noise() => redstone_diag::log(
            Level::Warn,
            format!("[dx12-native] dx12DestroyCommandEncoder ignored: {error}"),
        ),
        Err(error) => redstone_diag::log(
            Level::Error,
            format!("[dx12-native] dx12DestroyCommandEncoder failed: {error}"),
        ),
    }
}

/// `dx12BeginCommandList` (`wait_for_value = None`) / `dx12BeginCommandListWithWait`.
pub(crate) fn begin_command_list(
    handle: u64,
    wait_for_value: Option<u64>,
) -> Result<(), BridgeError> {
    with_bridge(|bridge| bridge.begin_command_list(handle, wait_for_value))
}

/// `dx12EndCommandList`.
pub(crate) fn end_command_list(handle: u64) -> Result<(), BridgeError> {
    with_bridge(|bridge| bridge.end_command_list(handle))
}

/// `dx12Submit`: returns the queue-fence value of this submission.
pub(crate) fn submit(handle: u64) -> Result<u64, BridgeError> {
    with_bridge(|bridge| bridge.submit_command_list(handle))
}

// -- asynchronous submitter worker callbacks ---------------------------------
//
// The three calls below run on the W5.s async worker thread (oracle `renderThreadFunc`,
// `native/src/dx12_device.cpp:7009-7259`). They take the same bridge mutex as every other export,
// so the registry, the command context and the deferred-delete queue stay single-threaded; the
// worker is only off the render thread's critical path. None of them touches JNI.

/// Worker: close + `ExecuteCommandLists` + signal this frame (`submitCommandList` on the worker).
pub(crate) fn async_submit_frame(ctx: u64) -> Result<u64, BridgeError> {
    with_bridge(|bridge| bridge.submit_command_list(ctx))
}

/// Worker: present the frame's acquired back buffer (`presentSurface` on the worker).
pub(crate) fn async_present_frame(surface: u64) -> Result<(), BridgeError> {
    with_bridge(|bridge| bridge.present_surface(surface))
}

/// Worker: close a list a stalled frame left open (the oracle's timeout guard).
///
/// Best effort by construction: the render thread may already have taken the list over through
/// the synchronous fallback, in which case the context reports a closed list and this is a no-op.
pub(crate) fn async_close_stray_list(ctx: u64) {
    match with_bridge(|bridge| bridge.end_command_list(ctx)) {
        Ok(()) => diag!(
            Level::Debug,
            "[dx12-async] closed the stray list ctx=0x{ctx:016X}"
        ),
        Err(error) if error.is_handle_noise() => diag!(
            Level::Debug,
            "[dx12-async] stray list close skipped: {error}"
        ),
        Err(error) => diag!(Level::Warn, "[dx12-async] stray list close failed: {error}"),
    }
}

/// `dx12IsListOpen`.
pub(crate) fn is_list_open(handle: u64) -> Result<bool, BridgeError> {
    with_bridge(|bridge| bridge.is_list_open(handle))
}

/// `dx12GetFenceValue`: the global queue fence (the oracle ignored `ctx`; the Rust bridge
/// still validates it, so a stale encoder fails fast instead of reading a shared counter).
pub(crate) fn fence_value(handle: u64) -> Result<u64, BridgeError> {
    with_bridge(|bridge| bridge.fence_value(handle))
}

/// `dx12WaitForFence`: `Ok(false)` is a timeout, never an exception.
///
/// A negative `timeoutNs` is the Java `awaitCompletion(-1)` / "wait indefinitely" form. The
/// frozen oracle receives it as an unsigned cast (a huge ns value) and clamps the Win32 wait to
/// ~49.7 days; we preserve that by mapping any negative value to `u64::MAX` instead of rejecting
/// it. Rejecting it aborts `MappableRingBuffer.currentBuffer` on the first GUI frame.
pub(crate) fn wait_for_fence(
    handle: u64,
    value: u64,
    timeout_ns: i64,
) -> Result<bool, BridgeError> {
    let timeout_ns = if timeout_ns < 0 {
        u64::MAX
    } else {
        timeout_ns as u64
    };
    with_bridge(|bridge| bridge.wait_for_fence(handle, value, timeout_ns))
}

/// `dx12CopyBuffer`.
pub(crate) fn copy_buffer(
    handle: u64,
    source: u64,
    source_offset: i64,
    destination: u64,
    destination_offset: i64,
    size: i64,
) -> Result<(), BridgeError> {
    with_bridge(|bridge| {
        bridge.copy_buffer(
            handle,
            source,
            source_offset,
            destination,
            destination_offset,
            size,
        )
    })
}

/// `dx12WriteToTexture`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn write_to_texture(
    handle: u64,
    staging: u64,
    staging_offset: i64,
    width: i32,
    height: i32,
    texture: u64,
    mip: i32,
    layer: i32,
    destination_x: i32,
    destination_y: i32,
) -> Result<(), BridgeError> {
    with_bridge(|bridge| {
        bridge.write_to_texture(
            handle,
            staging,
            staging_offset,
            width,
            height,
            texture,
            mip,
            layer,
            destination_x,
            destination_y,
        )
    })
}

/// `dx12CopyBufferToTexture`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn copy_buffer_to_texture(
    handle: u64,
    source: u64,
    source_offset: i64,
    source_width: i32,
    source_height: i32,
    texture: u64,
    mip: i32,
    layer: i32,
    destination_x: i32,
    destination_y: i32,
    width: i32,
    height: i32,
) -> Result<(), BridgeError> {
    with_bridge(|bridge| {
        bridge.copy_buffer_to_texture(
            handle,
            source,
            source_offset,
            source_width,
            source_height,
            texture,
            mip,
            layer,
            destination_x,
            destination_y,
            width,
            height,
        )
    })
}

/// `dx12CopyTextureToBuffer`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn copy_texture_to_buffer(
    handle: u64,
    texture: u64,
    mip: i32,
    layer: i32,
    source_x: i32,
    source_y: i32,
    width: i32,
    height: i32,
    destination: u64,
    destination_offset: i64,
) -> Result<(), BridgeError> {
    with_bridge(|bridge| {
        bridge.copy_texture_to_buffer(
            handle,
            texture,
            mip,
            layer,
            source_x,
            source_y,
            width,
            height,
            destination,
            destination_offset,
        )
    })
}

/// `dx12CopyTextureToTexture`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn copy_texture_to_texture(
    handle: u64,
    source: u64,
    destination: u64,
    mip: i32,
    layer: i32,
    source_x: i32,
    source_y: i32,
    destination_x: i32,
    destination_y: i32,
    width: i32,
    height: i32,
) -> Result<(), BridgeError> {
    with_bridge(|bridge| {
        bridge.copy_texture_to_texture(
            handle,
            source,
            destination,
            mip,
            layer,
            source_x,
            source_y,
            destination_x,
            destination_y,
            width,
            height,
        )
    })
}

// -- render passes and draws --------------------------------------------------

/// `dx12BeginRenderPass`: resolve the flattened attachment lists, then bind + clear the pass.
pub(crate) fn begin_render_pass(
    handle: u64,
    colors: &[ColorPassRequest],
    depth: Option<DepthPassRequest>,
    area: [i32; 4],
) -> Result<(), BridgeError> {
    with_bridge(|bridge| bridge.begin_render_pass(handle, colors, depth, area))
}

/// `dx12EndRenderPass`: idempotent, like the oracle (`if (!inRenderPass) return true`).
pub(crate) fn end_render_pass(handle: u64) -> Result<(), BridgeError> {
    with_bridge(|bridge| bridge.end_render_pass(handle))
}

/// `dx12ClearColorTexture`.
pub(crate) fn clear_color_texture(
    handle: u64,
    texture: u64,
    color: [f32; 4],
) -> Result<(), BridgeError> {
    with_bridge(|bridge| bridge.clear_color_texture(handle, texture, color))
}

/// `dx12ClearColorTextureRegion`.
pub(crate) fn clear_color_texture_region(
    handle: u64,
    texture: u64,
    color: [f32; 4],
    rect: [i32; 4],
) -> Result<(), BridgeError> {
    with_bridge(|bridge| bridge.clear_color_texture_region(handle, texture, color, rect))
}

/// `dx12ClearDepthTexture`.
pub(crate) fn clear_depth_texture(
    handle: u64,
    texture: u64,
    depth: f64,
) -> Result<(), BridgeError> {
    with_bridge(|bridge| bridge.clear_depth_texture(handle, texture, depth))
}

/// `dx12ClearDepthTextureRegion`.
pub(crate) fn clear_depth_texture_region(
    handle: u64,
    texture: u64,
    depth: f64,
    rect: [i32; 4],
) -> Result<(), BridgeError> {
    with_bridge(|bridge| bridge.clear_depth_texture_region(handle, texture, depth, rect))
}

/// `dx12SetScissor`.
pub(crate) fn set_scissor(handle: u64, area: [i32; 4]) -> Result<(), BridgeError> {
    with_bridge(|bridge| bridge.set_scissor(handle, area))
}

/// `dx12SetVertexBuffer`.
pub(crate) fn set_vertex_buffer(
    handle: u64,
    slot: i32,
    buffer: u64,
    offset: i64,
    stride: i32,
) -> Result<(), BridgeError> {
    with_bridge(|bridge| bridge.set_vertex_buffer(handle, slot, buffer, offset, stride))
}

/// `dx12SetIndexBuffer`.
pub(crate) fn set_index_buffer(
    handle: u64,
    buffer: u64,
    index_type: i32,
) -> Result<(), BridgeError> {
    with_bridge(|bridge| bridge.set_index_buffer(handle, buffer, index_type))
}

/// `dx12PushDescriptors`.
pub(crate) fn push_descriptors(
    handle: u64,
    requests: &[PushBindingRequest],
) -> Result<(), BridgeError> {
    with_bridge(|bridge| bridge.push_descriptors(handle, requests))
}

/// `dx12Draw`.
pub(crate) fn draw(
    handle: u64,
    vertex_count: i32,
    instance_count: i32,
    first_vertex: i32,
    first_instance: i32,
) -> Result<(), BridgeError> {
    with_bridge(|bridge| {
        bridge.draw(
            handle,
            vertex_count,
            instance_count,
            first_vertex,
            first_instance,
        )
    })
}

/// `dx12DrawIndexed`.
pub(crate) fn draw_indexed(
    handle: u64,
    index_count: i32,
    instance_count: i32,
    first_index: i32,
    base_vertex: i32,
    first_instance: i32,
) -> Result<(), BridgeError> {
    with_bridge(|bridge| {
        bridge.draw_indexed(
            handle,
            index_count,
            instance_count,
            first_index,
            base_vertex,
            first_instance,
        )
    })
}

/// `dx12DrawIndexedBatch` (ABI v2): replay the per-draw root CBV + draw arguments in one call.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_indexed_batch(
    handle: u64,
    count: i32,
    cbv_index: i32,
    cbv_buffers: &[i64],
    cbv_offsets: &[i64],
    index_counts: &[i32],
    first_indices: &[i32],
    base_vertices: &[i32],
    instance_count: i32,
    first_instance: i32,
) -> Result<(), BridgeError> {
    with_bridge(|bridge| {
        bridge.draw_indexed_batch(
            handle,
            count,
            cbv_index,
            cbv_buffers,
            cbv_offsets,
            index_counts,
            first_indices,
            base_vertices,
            instance_count,
            first_instance,
        )
    })
}

/// `dx12DrawIndexedIndirect`.
pub(crate) fn draw_indexed_indirect(
    handle: u64,
    commands: u64,
    offset: i64,
    draw_count: i32,
) -> Result<(), BridgeError> {
    with_bridge(|bridge| bridge.draw_indexed_indirect(handle, commands, offset, draw_count))
}

/// `dx12DrawIndirect`.
pub(crate) fn draw_indirect(
    handle: u64,
    commands: u64,
    offset: i64,
    draw_count: i32,
) -> Result<(), BridgeError> {
    with_bridge(|bridge| bridge.draw_indirect(handle, commands, offset, draw_count))
}

/// `dx12DrawIndexedIndirectCount` (the ABI's orphan export, now wired).
pub(crate) fn draw_indexed_indirect_count(
    handle: u64,
    commands: u64,
    offset: i64,
    count_buffer: u64,
    count_offset: i64,
    max_command_count: i32,
) -> Result<(), BridgeError> {
    with_bridge(|bridge| {
        bridge.draw_indexed_indirect_count(
            handle,
            commands,
            offset,
            count_buffer,
            count_offset,
            max_command_count,
        )
    })
}

/// `dx12MapBuffer`: map the range and hand back the mapped pointer plus its length.
///
/// The mapping belongs to the registered `Buffer` and persists until `dx12UnmapBuffer` (or the
/// object's destruction); the caller must not retain the Java `ByteBuffer` past that point
/// (`renderer/docs/ABI.md`).
pub(crate) fn map_buffer(
    handle: u64,
    offset: i64,
    length: i64,
    read: bool,
    write: bool,
) -> Result<(*mut u8, usize), BridgeError> {
    let offset = u64::try_from(offset).map_err(|_| BridgeError::Argument {
        message: format!("dx12MapBuffer offset must not be negative (got {offset})"),
    })?;
    let length = u64::try_from(length).map_err(|_| BridgeError::Argument {
        message: format!("dx12MapBuffer length must not be negative (got {length})"),
    })?;
    let access = match (read, write) {
        (false, true) => MapAccess::Write,
        (true, false) => MapAccess::Read,
        (true, true) => MapAccess::ReadWrite,
        (false, false) => {
            return Err(BridgeError::Argument {
                message: "dx12MapBuffer needs read and/or write; neither was requested".to_owned(),
            });
        }
    };
    let pointer = with_bridge(|bridge| bridge.map_buffer_ptr(handle, offset, length, access))?;
    let length = usize::try_from(length).map_err(|_| BridgeError::Argument {
        message: format!("dx12MapBuffer length {length} does not fit a host usize"),
    })?;
    Ok((pointer, length))
}

/// `dx12UnmapBuffer`. Best-effort: an unknown/stale handle is a warning, never a Java exception
/// (Java's `MappedView.close()` runs on cleanup paths).
pub(crate) fn unmap_buffer(handle: u64) {
    if handle == 0 {
        return;
    }
    if let Err(error) = with_bridge(|bridge| bridge.unmap(handle)) {
        redstone_diag::log(
            Level::Warn,
            format!("[dx12-native] dx12UnmapBuffer ignored: {error}"),
        );
    }
}

/// `dx12DestroyResource`. Best-effort like the oracle's `destroyObject`: a null or stale handle
/// is ignored with a warning, because Java closes resources from cleanup paths that must not
/// throw (and never throw while a command list is open).
pub(crate) fn destroy_resource(handle: u64) {
    if handle == 0 {
        return;
    }
    match with_bridge(|bridge| bridge.destroy(handle)) {
        Ok(()) => {}
        Err(error) if error.is_handle_noise() => redstone_diag::log(
            Level::Warn,
            format!("[dx12-native] dx12DestroyResource ignored: {error}"),
        ),
        Err(error) => redstone_diag::log(
            Level::Error,
            format!("[dx12-native] dx12DestroyResource failed: {error}"),
        ),
    }
}

// -- graphics pipelines -------------------------------------------------------

/// `dx12CreateGraphicsPipeline`: a registry handle, or `Err` for a malformed descriptor /
/// deterministic pipeline data error. Compile and PSO failures return `0` with the error logged
/// (the ABI's "invalid pipeline, skip it" contract).
pub(crate) fn create_graphics_pipeline(bytes: &[u8]) -> Result<u64, BridgeError> {
    with_bridge(|bridge| bridge.create_graphics_pipeline(bytes))
}

/// `dx12SetPipeline`: binds the variant and the draw state; a failure is the caller's `false`.
pub(crate) fn set_pipeline(ctx: u64, pipeline: u64, has_depth: bool) -> Result<(), BridgeError> {
    with_bridge(|bridge| bridge.set_pipeline(ctx, pipeline, has_depth))
}

/// `dx12DestroyPipeline`. Best-effort like `dx12DestroyResource`: Java's `close()` must never
/// throw, so an unknown/stale handle is a warning and a deferred release is fine.
pub(crate) fn destroy_pipeline(handle: u64) {
    if handle == 0 {
        return;
    }
    match with_bridge(|bridge| bridge.destroy_pipeline(handle)) {
        Ok(()) => {}
        Err(error) if error.is_handle_noise() => redstone_diag::log(
            Level::Warn,
            format!("[dx12-native] dx12DestroyPipeline ignored: {error}"),
        ),
        Err(error) => redstone_diag::log(
            Level::Error,
            format!("[dx12-native] dx12DestroyPipeline failed: {error}"),
        ),
    }
}

// -- compute pipelines --------------------------------------------------------

/// `dx12CreateComputePipeline`: a registry handle, or `0` after logging a compile/build reason.
/// `Err` only for a device/session-level failure (the caller reports it and returns `0`).
pub(crate) fn create_compute_pipeline(
    source: &[u8],
    srv_count: i32,
    uav_count: i32,
    const_count: i32,
) -> Result<u64, BridgeError> {
    with_bridge(|bridge| bridge.create_compute_pipeline(source, srv_count, uav_count, const_count))
}

/// `dx12DestroyComputePipeline`. Best-effort: Java's close paths must never throw.
pub(crate) fn destroy_compute_pipeline(handle: u64) {
    if handle == 0 {
        return;
    }
    match with_bridge(|bridge| bridge.destroy_compute_pipeline(handle)) {
        Ok(()) => {}
        Err(error) if error.is_handle_noise() => redstone_diag::log(
            Level::Warn,
            format!("[dx12-native] dx12DestroyComputePipeline ignored: {error}"),
        ),
        Err(error) => redstone_diag::log(
            Level::Error,
            format!("[dx12-native] dx12DestroyComputePipeline failed: {error}"),
        ),
    }
}

/// `dx12DispatchCompute`: `Ok(())` = the Dispatch was recorded, `Err(reason)` = the Java `String`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn dispatch_compute(
    ctx: u64,
    pipeline: u64,
    constants: &[i32],
    srvs: &[ComputeDispatchBinding],
    uavs: &[ComputeDispatchBinding],
    groups: [i32; 3],
) -> Result<(), String> {
    let mut guard = bridge()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let result = guard.dispatch_compute(ctx, pipeline, constants, srvs, uavs, groups);
    if let Err(reason) = &result {
        if guard.compute_dispatch_last_error.as_deref() != Some(reason.as_str()) {
            redstone_diag::log(
                Level::Warn,
                format!("[dx12-native] dx12DispatchCompute failed: {reason}"),
            );
            guard.compute_dispatch_last_error = Some(reason.clone());
        }
    } else {
        guard.compute_dispatch_last_error = None;
    }
    result
}

// -- surfaces ----------------------------------------------------------------

/// `dx12CreateSurface`: returns `0` with a logged error instead of throwing.
///
/// `Dx12GpuSurface`'s constructor turns a zero handle into its own `IllegalStateException`
/// exactly like the frozen DLL; the oracle also only printed the error here
/// (`jni_bridge_p5.cpp:47-58`).
pub(crate) fn create_surface(hwnd: u64) -> Result<u64, BridgeError> {
    with_bridge(|bridge| bridge.create_surface(hwnd))
}

/// `dx12SurfacePresentModes`: the 26.4 DXGI contract for the newest surface.
///
/// With tearing the list is `{IMMEDIATE, MAILBOX, FIFO}` (`{0, 1, 2}`); without tearing it is
/// `{MAILBOX, FIFO}` (`{1, 2}`). There is no `FIFO_RELAXED` in DXGI's flip model.
pub(crate) fn surface_present_modes() -> Vec<i32> {
    with_bridge(|bridge| Ok(bridge.surface_present_modes().to_vec()))
        .unwrap_or_else(|_| vec![PresentMode::Mailbox.ordinal(), PresentMode::Fifo.ordinal()])
}

/// `dx12ConfigureSurface`: `Ok` is Java's `true` (every oracle success path, including the
/// zero-size/invalid-height guards and the unchanged-size no-op).
pub(crate) fn configure_surface(
    handle: u64,
    width: i32,
    height: i32,
    present_mode: i32,
) -> Result<(), BridgeError> {
    // ResizeBuffers releases the back buffers. Let the async worker finish/drop the frame that
    // presents to this surface first: the oracle drains the device before ResizeBuffers, and a
    // concurrent Present would race the release.
    crate::async_render::quiesce_if_surface(handle);
    with_bridge(|bridge| bridge.configure_surface(handle, width, height, present_mode))
}

/// `dx12AcquireSurface`.
pub(crate) fn acquire_surface(handle: u64) -> Result<(), BridgeError> {
    // P48 present gate, the oracle's `waitForPendingPresents` (`dx12_device.cpp:7279-7288`):
    // `GetCurrentBackBufferIndex` rotates only after Present, and the async worker now owns that
    // Present, so the next acquire must wait for it. Usually a no-op (the worker presents while
    // the render thread records the next frame).
    crate::async_render::wait_for_present();
    with_bridge(|bridge| bridge.acquire_surface(handle))
}

/// `dx12PresentSurface`.
pub(crate) fn present_surface(handle: u64) -> Result<(), BridgeError> {
    // The worker owns this frame's Present once `dx12AsyncRenderBeginFrame` accepted it; Java's
    // `GpuSurface.present()` runs every frame and must not flip the swapchain a second time
    // (`jni_bridge_p5.cpp:344-366`: a double Present was the "window flashes random colours" bug).
    if crate::async_render::owns_present(handle) {
        diag!(
            Level::Debug,
            "[dx12-async] dx12PresentSurface skipped: the worker owns this frame's Present \
             handle=0x{handle:016X}"
        );
        return Ok(());
    }
    with_bridge(|bridge| bridge.present_surface(handle))
}

/// `dx12BlitSurface`.
pub(crate) fn blit_surface(ctx: u64, surface: u64, texture: u64) -> Result<(), BridgeError> {
    with_bridge(|bridge| bridge.blit_surface(ctx, surface, texture))
}

/// `dx12SetHudOverlay`: store/clear the `hud_native` GUI target the next blit composites.
///
/// No `Result`: the ABI export is `void` and its Java caller (`Dx12HudTarget.pushOverlay`) does
/// not catch, so every failure is a logged skip with a counter, never an exception.
pub(crate) fn set_hud_overlay(texture: u64, width: i32, height: i32) {
    if let Err(error) = with_bridge(|bridge| {
        bridge.set_hud_overlay(texture, width, height);
        Ok(())
    }) {
        // `with_bridge` only fails if the closure does; this is unreachable but a poisoned
        // mutex must not take the frame down.
        redstone_diag::log(
            Level::Error,
            format!("[dx12-hud] dx12SetHudOverlay failed: {error}"),
        );
    }
}

/// `dx12GetBackBufferHandle`: the acquired back buffer's raw COM pointer, `0` when none.
pub(crate) fn surface_back_buffer_handle(handle: u64) -> Result<u64, BridgeError> {
    with_bridge(|bridge| bridge.surface_back_buffer_handle(handle))
}

/// `dx12IsSurfaceSuboptimal`.
pub(crate) fn surface_is_suboptimal(handle: u64) -> Result<bool, BridgeError> {
    with_bridge(|bridge| bridge.surface_is_suboptimal(handle))
}

/// `dx12GetActiveSurfaceHandle`: `0` before the first successful configure / after destroy.
pub(crate) fn active_surface_handle() -> u64 {
    with_bridge(|bridge| Ok(bridge.active_surface_handle())).unwrap_or(0)
}

/// Raw device/queue/active-colour handles for the ABI's interop exports.
pub(crate) fn device_raw_handle() -> u64 {
    with_bridge(|bridge| Ok(bridge.device_raw_handle())).unwrap_or(0)
}

pub(crate) fn queue_raw_handle() -> u64 {
    with_bridge(|bridge| Ok(bridge.queue_raw_handle())).unwrap_or(0)
}

pub(crate) fn active_color_texture_handle() -> u64 {
    with_bridge(|bridge| Ok(bridge.active_color_texture_handle())).unwrap_or(0)
}

/// `dx12EnumerateAdapters`: adapter-list JSON, never null.
pub(crate) fn adapters_json() -> String {
    with_bridge(|bridge| Ok(bridge.adapters_json())).unwrap_or_else(|_| "[]".to_owned())
}

/// `dx12ReadbackSurfacePixels`: `int[36]` of 3x3 RGBA samples.
pub(crate) fn readback_surface_pixels(handle: u64) -> Result<Vec<i32>, BridgeError> {
    with_bridge(|bridge| bridge.readback_surface_pixels(handle))
}

/// `dx12DumpSurfaceToPpm`: the presented swapchain back buffer as a top-down P6 PPM.
pub(crate) fn dump_surface_to_ppm(
    handle: u64,
    path: &str,
) -> Result<surface_dump::DumpReport, BridgeError> {
    with_bridge(|bridge| bridge.dump_surface_to_ppm(handle, path))
}

/// `dx12DestroySurface`. Best-effort like `dx12DestroyResource`: a stale/unknown handle is a
/// warning and a failed teardown wait is logged, never thrown (`ABI.md` §4).
pub(crate) fn destroy_surface(handle: u64) {
    if handle == 0 {
        return;
    }
    // The worker presents this surface. Destroying the swapchain while it is still presenting
    // would race `Present`/`ResizeBuffers`; drop the in-flight frame and join the worker idle
    // first (the oracle's `destroySurface` calls `waitForRenderThreadSubmit`,
    // `dx12_surface.cpp:1840`).
    crate::async_render::quiesce_if_surface(handle);
    match with_bridge(|bridge| bridge.destroy_surface(handle)) {
        Ok(()) => {}
        Err(error) if error.is_handle_noise() => redstone_diag::log(
            Level::Warn,
            format!("[dx12-native] dx12DestroySurface ignored: {error}"),
        ),
        Err(error) => redstone_diag::log(
            Level::Error,
            format!("[dx12-native] dx12DestroySurface failed: {error}"),
        ),
    }
}

// -- RT pipeline helpers (W4.4/W4.5) -----------------------------------------

/// Resolve a Java view-or-texture handle to the backing texture handle.
fn texture_from_view_or_texture(
    objects: &HandleTable<Object>,
    handle: u64,
) -> Result<u64, BridgeError> {
    match objects.get(handle)? {
        Object::TextureView { texture, .. } => Ok(*texture),
        Object::Texture(_) => Ok(handle),
        other => Err(BridgeError::WrongKind {
            handle,
            expected: "texture view",
            actual: other.kind(),
        }),
    }
}

/// Resolve an optional texture handle: `0` means "absent", a view resolves to its texture, and an
/// unknown/wrong-kind handle is the caller's error (the frame exports turn it into `false`).
fn optional_texture<'a>(
    objects: &'a HandleTable<Object>,
    handle: u64,
    what: &'static str,
) -> Result<Option<&'a Texture>, BridgeError> {
    if handle == 0 {
        return Ok(None);
    }
    let handle = texture_from_view_or_texture(objects, handle)?;
    Ok(Some(texture_object(objects, handle, what)?))
}

/// Throttled Ray Regeneration live-failure log (first, every 600th, or a changed message).
fn note_rayregen_failure(failures: &mut u64, last: &mut Option<String>, error: &str) {
    *failures = failures.saturating_add(1);
    let changed = last.as_deref() != Some(error);
    *last = Some(error.to_owned());
    if *failures == 1 || *failures % 600 == 0 || changed {
        redstone_diag::log(
            Level::Warn,
            format!("[rt-denoise] live dispatch failed #{}: {error}", *failures),
        );
    }
}

/// Log one distinct live-NRC failure (frame or ensure) and return `false`.
fn note_nrc_frame_failure(last: &mut Option<String>, error: &str) -> bool {
    let changed = last.as_deref() != Some(error);
    *last = Some(error.to_owned());
    if changed {
        evidence(format!("[dx12-nrc-gi] live frame failed: {error}"));
    }
    false
}

/// Resolve a handle that must be a texture, logging the actual kind on error.
pub(crate) fn texture_object<'a>(
    objects: &'a HandleTable<Object>,
    handle: u64,
    what: &'static str,
) -> Result<&'a Texture, BridgeError> {
    match objects.get(handle) {
        Ok(Object::Texture(texture)) => Ok(texture),
        Ok(other) => {
            redstone_diag::log(
                Level::Warn,
                format!(
                    "[dx12-native] {what}: handle is a {}, not a texture",
                    other.kind()
                ),
            );
            Err(BridgeError::WrongKind {
                handle,
                expected: "texture",
                actual: other.kind(),
            })
        }
        Err(error) => {
            redstone_diag::log(Level::Warn, format!("[dx12-native] {what}: {error}"));
            Err(error)
        }
    }
}

/// Resolve a handle that must be a buffer.
pub(crate) fn buffer_object<'a>(
    objects: &'a HandleTable<Object>,
    handle: u64,
    what: &'static str,
) -> Result<&'a Buffer, BridgeError> {
    match objects.get(handle) {
        Ok(Object::Buffer(buffer)) => Ok(buffer),
        Ok(other) => {
            redstone_diag::log(
                Level::Warn,
                format!(
                    "[dx12-native] {what}: handle is a {}, not a buffer",
                    other.kind()
                ),
            );
            Err(BridgeError::WrongKind {
                handle,
                expected: "buffer",
                actual: other.kind(),
            })
        }
        Err(error) => {
            redstone_diag::log(Level::Warn, format!("[dx12-native] {what}: {error}"));
            Err(error)
        }
    }
}

/// Create or refresh the radiance RTPSO (retiring the old one on a sun-cone change).
fn ensure_radiance_pipeline(session: &mut Session) -> Result<bool, BridgeError> {
    let wanted = session.rt_sun_cone;
    if let Some(existing) = &session.rt_radiance {
        if existing.config().same_shader(&wanted) {
            return Ok(true);
        }
        let previous = existing.config();
        let old = session.rt_radiance.take().expect("checked above");
        redstone_diag::evidence(format!(
            "[rt-lighting] shader: sun-cone params changed (spp {}->{}, sunAngle {}->{}deg) - \
             rebuilding radiance RTPSO ({} in ring)",
            previous.samples,
            wanted.samples,
            previous.angle_text(),
            wanted.angle_text(),
            session.rt_radiance_retired.len() + 1
        ));
        session.rt_radiance_retired.push(old);
        while session.rt_radiance_retired.len() > redstone_rt::rtpso::RETIRE_DEPTH {
            session.rt_radiance_retired.remove(0);
        }
    }
    match redstone_rt::rtpso::RadiancePipeline::create(&session.device, wanted) {
        Ok(pipeline) => {
            session.rt_radiance = Some(pipeline);
            Ok(true)
        }
        Err(error) => {
            redstone_diag::log(
                Level::Warn,
                format!("[dx12-native] radiance RTPSO: {error}"),
            );
            Ok(false)
        }
    }
}

/// Create the reflection RTPSO once.
fn ensure_reflection_pipeline(session: &mut Session) -> Result<bool, BridgeError> {
    if session.rt_reflections.is_some() {
        return Ok(true);
    }
    match redstone_rt::rtpso::ReflectionPipeline::create(&session.device) {
        Ok(pipeline) => {
            session.rt_reflections = Some(pipeline);
            Ok(true)
        }
        Err(error) => {
            redstone_diag::log(
                Level::Warn,
                format!("[dx12-native] reflection RTPSO: {error}"),
            );
            Ok(false)
        }
    }
}

/// Create the opt-in path-tracing prototype RTPSO once, on first Java dispatch.
fn ensure_path_trace_pipeline(session: &mut Session) -> Result<bool, BridgeError> {
    if session.rt_path_trace.is_some() {
        return Ok(true);
    }
    match redstone_rt::rtpso::PathTracePipeline::create(&session.device) {
        Ok(pipeline) => {
            session.rt_path_trace = Some(pipeline);
            Ok(true)
        }
        Err(error) => {
            redstone_diag::log(
                Level::Warn,
                format!("[dx12-native] path-trace RTPSO: {error}"),
            );
            Ok(false)
        }
    }
}

/// What [`ensure_path_trace_rr_outputs`] must do for the requested render size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PathTraceRrOutputAction {
    /// The existing native-owned outputs already match the requested size.
    Reuse,
    /// No previous outputs exist yet.
    Create,
    /// The size changed: the previous outputs may still be in use by an earlier frame.
    Replace,
}

/// Decide whether the RR outputs need creating or replacing. A same-size request is the only
/// path that may skip both allocation and the GPU-idle wait; a size change must replace.
fn path_trace_rr_output_action(
    existing: Option<(u32, u32)>,
    width: u32,
    height: u32,
) -> PathTraceRrOutputAction {
    match existing {
        Some((w, h)) if w == width && h == height => PathTraceRrOutputAction::Reuse,
        Some(_) => PathTraceRrOutputAction::Replace,
        None => PathTraceRrOutputAction::Create,
    }
}

/// Ensure the four native-owned RGBA16F outputs used by the path-trace RR context exist at the
/// requested render size. Returns false (and logs once) if texture creation fails; the caller then
/// leaves the raw path-trace signals untouched.
///
/// On a size change the old outputs are dropped only **after** the device queue is idle: an
/// earlier submitted frame's RR dispatch still reads them through its per-slot descriptors.
/// The new outputs are created before the wait so a creation failure leaves the previous set
/// untouched, and the wait happens before the assignment drops the old set (a timeout keeps the
/// old outputs and returns false, which makes the caller fall back to the raw signals).
fn ensure_path_trace_rr_outputs(
    device: &Device,
    slot: &mut Option<([Texture; 4], u32, u32)>,
    width: u32,
    height: u32,
) -> bool {
    let existing = slot.as_ref().map(|(_, w, h)| (*w, *h));
    let action = path_trace_rr_output_action(existing, width, height);
    if action == PathTraceRrOutputAction::Reuse {
        return true;
    }
    let Ok(format) = GpuFormat::try_new(redstone_rt::stats::RGBA16F_ORDINAL) else {
        return false;
    };
    let usage = TextureUsage::from_raw(TextureUsage::TEXTURE_BINDING | TextureUsage::UAV);
    let mut created = Vec::with_capacity(4);
    for index in 0..4 {
        let description = match TextureDescription::texture_2d(format, width, height)
            .and_then(|description| description.with_usage(usage))
        {
            Ok(description) => description,
            Err(error) => {
                redstone_diag::log(
                    Level::Warn,
                    format!("[dx12-native] path-trace RR output {index} desc: {error}"),
                );
                return false;
            }
        };
        match Texture::create(device, &description) {
            Ok(texture) => created.push(texture),
            Err(error) => {
                redstone_diag::log(
                    Level::Warn,
                    format!("[dx12-native] path-trace RR output {index} create: {error}"),
                );
                return false;
            }
        }
    }
    let Ok(outputs) = <Vec<Texture> as TryInto<[Texture; 4]>>::try_into(created) else {
        return false;
    };
    if action == PathTraceRrOutputAction::Replace {
        if let Err(error) = device.wait_idle(Some(DEFAULT_WAIT_TIMEOUT)) {
            redstone_diag::log(
                Level::Warn,
                format!(
                    "[dx12-native] path-trace RR outputs: device idle before resize failed: \
                     {error}; keeping the previous outputs"
                ),
            );
            return false;
        }
        if let Some((old_w, old_h)) = existing {
            evidence(format!(
                "[dx12-native] path-trace RR outputs resized: {old_w}x{old_h} -> {width}x{height} \
                 (old outputs retired after device idle)"
            ));
        }
    }
    *slot = Some((outputs, width, height));
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use redstone_gpu::GpuFormat;

    /// The `GpuFormat` ordinals the RT exports classify by (`redstone_rt::stats`).
    ///
    /// `42` is `RGB16_FLOAT`, which D3D12 approximates to the *same* `R16G16B16A16_FLOAT`
    /// resource as `43` (`RGBA16_FLOAT`) — but the readbacks compare the Java ordinal on purpose,
    /// because that is the format the game's driver actually creates. Three probes were written
    /// with 42 while claiming "RGBA16F" and the GPU tier correctly rejected their readbacks
    /// (`unexpected mask format (ordinal 42; want RGBA16_FLOAT or R16_FLOAT)`); use these names
    /// instead of the raw numbers.
    const FMT_R16_FLOAT: i32 = 40;
    const FMT_RGBA16_FLOAT: i32 = 43;
    const FMT_R32_FLOAT: i32 = 44;

    #[test]
    fn gpu_timing_source_contract_labels_boundaries_and_docs() {
        let source = include_str!("state.rs");
        let docs = include_str!("../../../docs/GPU-TIMESTAMPS.md");
        let bench = include_str!("../../../../scripts/bench.ps1");
        let java = include_str!(
            "../../../../java-mod/src/main/java/com/xgdt/dx12/bench/Dx12BenchEntrypoint.java"
        );
        let java_encoder = include_str!(
            "../../../../java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12CommandEncoderBackend.java"
        );
        let java_backend = include_str!(
            "../../../../java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12RenderPassBackend.java"
        );
        let java_native =
            include_str!("../../../../java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12Native.java");
        // The Java sources are checked in with CRLF line endings on Windows; normalize so the
        // multi-line placement pins below are line-ending independent.
        let java_encoder = java_encoder.replace("\r\n", "\n");
        let java_backend = java_backend.replace("\r\n", "\n");
        let java_native = java_native.replace("\r\n", "\n");

        assert_eq!(redstone_gpu::GPU_PASS_COUNT, GpuPass::ALL.len());
        for pass in GpuPass::ALL {
            let row = format!("| `{}` |", pass.label());
            assert!(
                docs.contains(&row),
                "GPU-TIMESTAMPS.md coverage table has no row for {}",
                pass.label()
            );
            if pass.timing_scope().is_some() {
                // Java-emitted scopes (`world_raster` and the appended world frame-graph
                // passes) record both boundaries through the single dx12GpuTimingScope export
                // and the shared CommandEncoder helpers rather than two literal begin/end call
                // sites in state.rs. Their selectors and placements are pinned against the Java
                // encoder below.
                continue;
            }
            let variant = format!("GpuPass::{pass:?}");
            assert!(
                source.matches(&variant).count() >= 2,
                "{} needs distinct begin and end sites in state.rs",
                pass.label()
            );
        }

        // The new coverage must bracket the actual recording call, not merely mention the label.
        // PresentBlit has four spans (FSR copy/scaled blit and non-FSR scaled blit/copy); the
        // other new labels have one begin and one end site each.
        for (variant, anchor) in [
            ("Gbuffer", "gbuffer.frame("),
            ("RtDenoise", "rayregen.dispatch_live("),
            ("HandDenoise", "hand_denoise.dispatch("),
            ("NrcUpdate", "radiance_cache.record_frame("),
            ("PresentBlit", "surface_raw::copy_to_back_buffer("),
            ("HudComposite", "blit::record_hud_composite("),
            ("FgPrepare", "framegen.prepare(&inputs)"),
            ("RtBuild", "rt.build(device, &mut encoder.context)"),
        ] {
            let needle = format!("GpuPass::{variant}");
            let sites: Vec<usize> = source.match_indices(&needle).map(|(at, _)| at).collect();
            let call = source
                .find(anchor)
                .unwrap_or_else(|| panic!("missing boundary anchor {anchor}"));
            assert!(
                sites.len() >= 2,
                "{variant} must have at least a begin and an end site"
            );
            assert!(
                sites[0] < call && call < *sites.last().expect("sites non-empty"),
                "{variant} timestamps must bracket {anchor}"
            );
        }
        let present_blit = ["GpuPass::", "PresentBlit"].concat();
        assert_eq!(source.matches(&present_blit).count(), 8);

        // X-033 follow-up scope contract: contiguous numeric selectors appended in ordinal order
        // and pinned on both sides, one infallible native scope export, and Java begin/end
        // placements that bracket only the bounded 26.4 world render passes.
        let scope_contract = [
            (
                "GPU_TIMING_SCOPE_WORLD_RASTER",
                redstone_gpu::TIMING_SCOPE_WORLD_RASTER,
                GpuPass::WorldRaster,
            ),
            (
                "GPU_TIMING_SCOPE_WORLD_SKY",
                redstone_gpu::TIMING_SCOPE_WORLD_SKY,
                GpuPass::WorldSky,
            ),
            (
                "GPU_TIMING_SCOPE_WORLD_CLOUDS",
                redstone_gpu::TIMING_SCOPE_WORLD_CLOUDS,
                GpuPass::WorldClouds,
            ),
            (
                "GPU_TIMING_SCOPE_WORLD_WATER_MASK",
                redstone_gpu::TIMING_SCOPE_WORLD_WATER_MASK,
                GpuPass::WorldWaterMask,
            ),
            (
                "GPU_TIMING_SCOPE_WORLD_OUTLINE",
                redstone_gpu::TIMING_SCOPE_WORLD_OUTLINE,
                GpuPass::WorldOutline,
            ),
            (
                "GPU_TIMING_SCOPE_WORLD_SEE_THROUGH",
                redstone_gpu::TIMING_SCOPE_WORLD_SEE_THROUGH,
                GpuPass::WorldSeeThrough,
            ),
            (
                "GPU_TIMING_SCOPE_WORLD_ALWAYS_ON_TOP",
                redstone_gpu::TIMING_SCOPE_WORLD_ALWAYS_ON_TOP,
                GpuPass::WorldAlwaysOnTop,
            ),
            (
                "GPU_TIMING_SCOPE_WORLD_ALWAYS_ON_TOP_DEPTH",
                redstone_gpu::TIMING_SCOPE_WORLD_ALWAYS_ON_TOP_DEPTH,
                GpuPass::WorldAlwaysOnTopDepth,
            ),
        ];
        for (index, (constant, selector, pass)) in scope_contract.into_iter().enumerate() {
            assert_eq!(selector, index as u32 + 1);
            assert_eq!(pass.timing_scope(), Some(selector));
            assert_eq!(GpuPass::from_timing_scope(selector), Some(pass));
            assert!(
                java_native.contains(&format!("public static final int {constant} = {selector};"))
            );
        }
        assert_eq!(GpuPass::from_timing_scope(0), None);
        assert_eq!(GpuPass::from_timing_scope(9), None);
        assert_eq!(GpuPass::from_timing_scope(u32::MAX), None);
        assert!(source.contains("GpuPass::from_timing_scope(scope)"));
        assert!(java_native.contains(
            "public static native void dx12GpuTimingScope(long ctx, int scope, boolean begin);"
        ));
        assert!(
            java_encoder.contains("gpuTimingScopeRequested(System.getenv(\"DX12_GPU_TIMING\"))")
        );
        assert!(java_encoder.contains("return \"Main\".equals(label) || \"Solid\".equals(label);"));
        for (label, constant) in [
            ("Sky", "GPU_TIMING_SCOPE_WORLD_SKY"),
            ("Clouds", "GPU_TIMING_SCOPE_WORLD_CLOUDS"),
            ("Water mask", "GPU_TIMING_SCOPE_WORLD_WATER_MASK"),
            ("Outline", "GPU_TIMING_SCOPE_WORLD_OUTLINE"),
            ("See through features", "GPU_TIMING_SCOPE_WORLD_SEE_THROUGH"),
            (
                "Always on top features",
                "GPU_TIMING_SCOPE_WORLD_ALWAYS_ON_TOP",
            ),
        ] {
            assert!(
                java_encoder.contains(&format!("case \"{label}\" -> Dx12Native.{constant};")),
                "Java scope mapping lost {label} -> {constant}"
            );
        }
        assert!(java_encoder.contains("case \"Integrate always on top depth\" ->"));
        assert!(java_encoder.contains("Dx12Native.GPU_TIMING_SCOPE_WORLD_ALWAYS_ON_TOP_DEPTH;"));
        let begin_render = java_encoder
            .find("Dx12Native.dx12BeginRenderPass(this.ctx, colorTextures, colorMips,")
            .expect("Java dx12BeginRenderPass call");
        let open_scope = java_encoder
            .find("this.beginRenderPassTimingScope(plan);")
            .expect("Java render-pass scope begin");
        assert!(begin_render < open_scope);
        let close_scope = java_encoder
            .find(
                "int timingScope = pass.timingScope();\n\
                 \x20           if (timingScope != 0) {\n\
                 \x20               this.endRenderPassTimingScope(timingScope);\n\
                 \x20           }\n\
                 \x20       }\n\
                 \x20       Dx12Native.dx12EndRenderPass(this.ctx);",
            )
            .expect("Java render-pass scope end immediately before dx12EndRenderPass");
        assert!(open_scope < close_scope);
        assert!(java_encoder.contains("Dx12Native.dx12GpuTimingScope(this.ctx, scope, true);"));
        assert!(java_encoder.contains("Dx12Native.dx12GpuTimingScope(this.ctx, scope, false);"));
        assert!(java_backend.contains(
            "if (!Dx12CommandEncoderBackend.renderPassTimingScopeRequested() || this.refused) {"
        ));
        assert!(java_backend.contains(
            "return Dx12CommandEncoderBackend.timingScopeForPassLabel(this.plan.label());"
        ));

        // The bench switch owns the same exact environment gate the native session and Java bench
        // read; the default (no switch) clears it before any child launch.
        assert!(bench.contains("[switch]$GpuTiming"));
        assert!(bench.contains("$env:DX12_GPU_TIMING = '1'"));
        assert!(bench.contains("Remove-Item Env:DX12_GPU_TIMING"));
        assert!(java.contains("gpuTimingRequestedValue(System.getenv(\"DX12_GPU_TIMING\"))"));
    }

    /// One `#[ignore]` GPU probe's ABI session, torn down when the test scope ends.
    ///
    /// The probes drive the process-global [`BRIDGE`] (`dx12CreateDevice` and friends), not a
    /// local [`Bridge`]. A `OnceLock` is never dropped, so before this guard the validation sink
    /// never received its `[val-session] end` line and the factory gate failed 17 native probes
    /// with `validation: session 1: incomplete (no [val-session] end)` even though every test
    /// passed (GPU run `RUN-20261214-141420-d69ea3`). The guard also runs while a failed assertion
    /// unwinds, which keeps the real panic the reported error and still closes the session.
    ///
    /// The probes are one per process under `scripts/gpu-probes.ps1` (`--test-threads=1`); the
    /// process-global bridge already made a parallel run of them unsafe, teardown or not.
    struct ProbeSession;

    impl ProbeSession {
        /// Create the session device through the ABI path and arm the teardown.
        fn create() -> Self {
            let line = create_device().expect("device session");
            assert!(line.contains("D3D_FEATURE_LEVEL_"), "{line}");
            Self
        }
    }

    impl Drop for ProbeSession {
        fn drop(&mut self) {
            // Teardown cannot fail (it only drops owned state); never panic while unwinding.
            let _ = with_bridge(|bridge| {
                bridge.release_probe_gpu_state();
                Ok(())
            });
        }
    }

    #[test]
    fn probe_teardown_is_a_no_op_without_a_device_session() {
        // The guard also drops when a probe panicked before `create_device` (or after its own
        // teardown already ran); it must never create a session as a side effect.
        for _ in 0..2 {
            with_bridge(|bridge| {
                bridge.release_probe_gpu_state();
                Ok(())
            })
            .expect("teardown");
        }
        assert!(
            with_bridge(|bridge| Ok(bridge.session.is_none())).expect("bridge"),
            "teardown must not create a session"
        );
    }

    fn texture_description(mips: u32) -> TextureDescription {
        TextureDescription::texture_2d(GpuFormat::try_new(6).expect("ordinal 6"), 64, 32)
            .expect("texture description")
            .with_mip_levels(mips)
            .expect("mip levels")
    }

    #[test]
    fn zero_is_never_a_valid_handle() {
        assert_eq!(unpack_handle(0), None);
        let mut table = HandleTable::<u32>::default();
        assert!(matches!(
            table.get(0),
            Err(BridgeError::UnknownHandle { handle: 0 })
        ));
        let handle = table.insert(7);
        assert_ne!(handle, 0);
        assert_eq!(unpack_handle(handle), Some((0, FIRST_GENERATION)));
        assert_eq!(*table.get(handle).expect("live handle"), 7);
    }

    #[test]
    fn destroyed_handle_is_stale_and_slot_reuse_bumps_the_generation() {
        let mut table = HandleTable::<&'static str>::default();
        let first = table.insert("first");
        assert_eq!(table.take(first).expect("take"), "first");
        assert!(matches!(
            table.get(first),
            Err(BridgeError::StaleHandle { .. })
        ));

        let second = table.insert("second");
        assert_eq!(
            unpack_handle(second),
            Some((0, FIRST_GENERATION + 1)),
            "the freed slot is reused with a bumped generation"
        );
        assert!(matches!(
            table.get(first),
            Err(BridgeError::StaleHandle { .. })
        ));
        assert_eq!(*table.get(second).expect("live handle"), "second");
        assert_eq!(table.live(), 1);
        assert_eq!(table.slots.len(), 1, "the free list reuses one slot");
    }

    #[test]
    fn double_take_and_unknown_slots_are_rejected() {
        let mut table = HandleTable::<u32>::default();
        let handle = table.insert(1);
        assert!(table.take(handle).is_ok());
        assert!(matches!(
            table.take(handle),
            Err(BridgeError::StaleHandle { .. })
        ));
        // An index that was never allocated is "unknown", not "stale".
        assert!(matches!(
            table.get(pack_handle(9, FIRST_GENERATION)),
            Err(BridgeError::UnknownHandle { .. })
        ));
        // Generation 0 is malformed.
        assert_eq!(unpack_handle(1), None);
    }

    #[test]
    fn view_mip_requests_are_clamped_into_the_texture_chain() {
        let one_mip = texture_description(1);
        assert_eq!(clamp_view_mips(&one_mip, 0, 1), (0, 1));
        // Negative base / zero levels are the oracle's max(0)/max(1) boundary.
        assert_eq!(clamp_view_mips(&one_mip, -3, 0), (0, 1));
        // A base past the chain clamps to the last mip.
        assert_eq!(clamp_view_mips(&one_mip, 6, 1), (0, 1));

        let three_mips = texture_description(3);
        assert_eq!(clamp_view_mips(&three_mips, 1, 3), (1, 2));
        assert_eq!(clamp_view_mips(&three_mips, 9, 4), (2, 1));
    }

    #[test]
    fn zero_capabilities_line_keeps_the_oracle_field_order() {
        assert_eq!(
            ZERO_CAPABILITIES,
            "featureLevel=0_0;raytracing=0.0;device5=0;meshShader=none;vrs=0;samplerFeedback=none"
        );
    }

    #[test]
    fn a_fresh_bridge_has_no_session_and_reports_the_zero_capability_line() {
        let bridge = Bridge::default();
        assert!(bridge.session.is_none());
        assert!(
            bridge.encoders.get(0).is_err(),
            "no encoder handles before a device"
        );
        assert_eq!(bridge.capabilities(), ZERO_CAPABILITIES);
        assert_eq!(bridge.timestamp_frequency(), 0);
        assert!(matches!(bridge.session(), Err(BridgeError::NotInitialized)));
    }

    #[test]
    fn a_tombstone_query_pool_is_generation_checked_and_no_op_safe() {
        let mut bridge = Bridge::default();
        let pool = bridge
            .create_query_pool(6)
            .expect("a no-device query pool must still return a handle");
        assert_ne!(pool, 0, "the 26.4 TimerQuery crash was a zero handle");

        let entry = bridge.queries.get(pool).expect("registered pool");
        assert_eq!(entry.size(), 6);
        assert!(entry.is_tombstone(), "no session means the tombstone path");

        // A tombstone write records no GPU work, so it must not need a device/encoder.
        bridge
            .write_timestamp(0, pool, 5)
            .expect("tombstone write with a zero ctx");
        assert_eq!(bridge.queries.get(pool).expect("pool").writes, 1);
        assert_eq!(bridge.read_query_value(pool, 5).expect("read"), 0);
        assert_eq!(
            bridge.read_query_values(pool, 0, 6).expect("range"),
            vec![0; 6]
        );
        assert_eq!(
            bridge.read_query_values(pool, 3, 0).expect("empty range"),
            Vec::<i64>::new()
        );

        // Argument errors still throw; Java's ensureRange is the only writer of these values.
        assert!(matches!(
            bridge.write_timestamp(0, pool, -1),
            Err(BridgeError::Argument { .. })
        ));
        assert!(matches!(
            bridge.write_timestamp(0, pool, 6),
            Err(BridgeError::Argument { .. })
        ));
        assert!(matches!(
            bridge.read_query_values(pool, 0, 7),
            Err(BridgeError::Argument { .. })
        ));
        assert!(matches!(
            bridge.read_query_values(pool, 1, -1),
            Err(BridgeError::Argument { .. })
        ));
        assert!(matches!(
            bridge.create_query_pool(0),
            Err(BridgeError::Argument { .. })
        ));
        assert!(matches!(
            bridge.create_query_pool(-2),
            Err(BridgeError::Argument { .. })
        ));

        // Destroy validates the handle, and a destroyed pool is stale rather than reusable.
        bridge.destroy_query_pool(pool).expect("destroy");
        assert!(matches!(
            bridge.read_query_value(pool, 0),
            Err(BridgeError::StaleHandle { .. })
        ));
        assert!(matches!(
            bridge.destroy_query_pool(pool),
            Err(BridgeError::StaleHandle { .. })
        ));

        // A fresh pool reuses the slot with a bumped generation (the registry contract).
        let second = bridge.create_query_pool(2).expect("second pool");
        assert_eq!(
            unpack_handle(second).map(|(_, generation)| generation),
            Some(FIRST_GENERATION + 1)
        );
        bridge.destroy_query_pool(second).expect("destroy second");
    }

    #[test]
    fn a_device_free_query_pool_keeps_timestamp_now_as_the_documented_zero() {
        assert_eq!(timestamp_now(), 0);
        assert_eq!(timestamp_now(), 0);
    }

    #[test]
    fn release_is_deferred_only_while_a_list_is_open_or_the_gpu_is_behind() {
        // Idle: nothing references the object, release now.
        assert!(!should_defer_release(0, 7, 7));
        assert!(!should_defer_release(0, 0, 0));
        // An open list may already have recorded a reference that is not submitted yet.
        assert!(should_defer_release(1, 7, 7));
        assert!(should_defer_release(1, 0, 0));
        // Submitted work the GPU has not finished.
        assert!(should_defer_release(0, 7, 6));
        assert!(!should_defer_release(0, 7, 8));
    }

    #[test]
    fn two_handles_resolve_one_mutable_and_one_shared() {
        let mut table = HandleTable::<u32>::default();
        let first = table.insert(10);
        let second = table.insert(20);
        let (mutable, shared) = table
            .get_mut_and_ref(second, first)
            .expect("distinct slots");
        *mutable = 21;
        assert_eq!(*shared, 10);
        let (mutable, shared) = table
            .get_mut_and_ref(first, second)
            .expect("reversed order");
        *mutable = 11;
        assert_eq!(*shared, 21);
        assert_eq!(*table.get(first).expect("first"), 11);
        assert_eq!(*table.get(second).expect("second"), 21);
        // The same object twice cannot be split into two references.
        assert!(matches!(
            table.get_mut_and_ref(first, first),
            Err(BridgeError::Argument { .. })
        ));
        // A stale handle is rejected before any reference is produced.
        table.take(second).expect("take");
        assert!(matches!(
            table.get_mut_and_ref(first, second),
            Err(BridgeError::StaleHandle { .. })
        ));
    }

    #[test]
    fn negative_command_arguments_are_named_in_the_error() {
        assert_eq!(non_negative_u64("dstOffset", 0).expect("zero"), 0);
        assert_eq!(non_negative_u32("w", 8).expect("positive"), 8);
        let error = non_negative_u32("w", -1).expect_err("negative");
        assert!(
            error.to_string().contains("w must not be negative"),
            "{error}"
        );
        let error = non_negative_u64("dstOffset", -4).expect_err("negative");
        assert!(
            error.to_string().contains("dstOffset must not be negative"),
            "{error}"
        );
    }

    #[test]
    fn surface_present_modes_follow_the_26_4_dxgi_contract() {
        // Java ordinals {IMMEDIATE=0, MAILBOX=1, FIFO=2, FIFO_RELAXED=3}. 26.4's DXGI surface
        // advertises IMMEDIATE only with tearing; MAILBOX/FIFO always; never FIFO_RELAXED.
        assert_eq!(PresentMode::supported_ordinals(true), [0, 1, 2]);
        assert_eq!(PresentMode::supported_ordinals(false), [1, 2]);
        for ordinal in PresentMode::supported_ordinals(true)
            .iter()
            .chain(PresentMode::supported_ordinals(false))
        {
            assert!(
                PresentMode::from_ordinal(*ordinal).is_some(),
                "ordinal {ordinal} must parse"
            );
        }
        assert!(
            !PresentMode::supported_ordinals(true).contains(&PresentMode::FifoRelaxed.ordinal())
        );
        assert!(PresentMode::from_ordinal(4).is_none());
    }

    #[test]
    fn readback_row_pitch_is_two_hundred_and_fifty_six_aligned() {
        assert_eq!(aligned_pitch(1, 4).expect("1x4"), 256);
        assert_eq!(aligned_pitch(64, 4).expect("64x4"), 256);
        assert_eq!(aligned_pitch(640, 4).expect("640 R8G8B8A8"), 2560);
        assert_eq!(aligned_pitch(65, 4).expect("65x4"), 512);
    }

    #[test]
    fn sdr_back_buffer_samples_are_row_major_3x3_rgba() {
        // 4x4 RGBA8, row pitch 256: every texel is (x*10, y*10, 1, 255).
        let width = 4u32;
        let height = 4u32;
        let pitch = 256usize;
        let mut bytes = vec![0u8; pitch * height as usize];
        for y in 0..height as usize {
            for x in 0..width as usize {
                let offset = y * pitch + x * 4;
                bytes[offset] = (x * 10) as u8;
                bytes[offset + 1] = (y * 10) as u8;
                bytes[offset + 2] = 1;
                bytes[offset + 3] = 255;
            }
        }
        let samples = sample_back_buffer(
            &bytes,
            pitch as u32,
            width,
            height,
            DXGI_FORMAT_R8G8B8A8_UNORM,
        );
        assert_eq!(samples.len(), 36);
        // (0,0)
        assert_eq!(&samples[0..4], &[0, 0, 1, 255]);
        // (2,2) centre, row 1 column 1 of the 3x3 grid
        assert_eq!(&samples[16..20], &[20, 20, 1, 255]);
        // (3,3) bottom-right, row 2 column 2
        assert_eq!(&samples[32..36], &[30, 30, 1, 255]);
    }

    #[test]
    fn hdr10_texels_scale_channels_without_a_pq_decode() {
        // R10G10B10A2 little-endian white: R=G=B=1023, A=3.
        let white = 1023u32 | (1023 << 10) | (1023 << 20) | (3 << 30);
        assert_eq!(
            decode_texel(&white.to_le_bytes(), DXGI_FORMAT_R10G10B10A2_UNORM),
            [255, 255, 255, 255]
        );
        // Black keeps its zero alpha (the "is the frame black?" diagnostic).
        assert_eq!(
            decode_texel(&0u32.to_le_bytes(), DXGI_FORMAT_R10G10B10A2_UNORM),
            [0, 0, 0, 0]
        );
        // A single full red channel.
        assert_eq!(
            decode_texel(&1023u32.to_le_bytes(), DXGI_FORMAT_R10G10B10A2_UNORM),
            [255, 0, 0, 0]
        );
    }

    #[test]
    fn the_surface_readback_packs_3x3_rgba_in_row_major_top_down_order() {
        // 4x3 R8G8B8A8 stage, pitch 16 (no alignment padding at 4 texels/row).
        // Each texel is `(x + 1, y + 1, 100 + x, 255)` so a transposed/flipped sample is visible.
        let mut bytes = vec![0u8; 16 * 3];
        for y in 0..3usize {
            for x in 0..4usize {
                let at = y * 16 + x * 4;
                bytes[at] = (x + 1) as u8;
                bytes[at + 1] = (y + 1) as u8;
                bytes[at + 2] = (100 + x) as u8;
                bytes[at + 3] = 255;
            }
        }
        let pixels = sample_back_buffer(&bytes, 16, 4, 3, DXGI_FORMAT_R8G8B8A8_UNORM);
        assert_eq!(pixels.len(), 36);
        // xs = [0, 2, 3], ys = [0, 1, 2]; the oracle's row order is top -> middle -> bottom.
        let sample = |index: usize| {
            [
                pixels[index * 4],
                pixels[index * 4 + 1],
                pixels[index * 4 + 2],
                pixels[index * 4 + 3],
            ]
        };
        let expected = [
            // Top row: TL, TM, TR.
            [1, 1, 100, 255],
            [3, 1, 102, 255],
            [4, 1, 103, 255],
            // Middle row: ML, MC, MR.
            [1, 2, 100, 255],
            [3, 2, 102, 255],
            [4, 2, 103, 255],
            // Bottom row: BL, BM, BR.
            [1, 3, 100, 255],
            [3, 3, 102, 255],
            [4, 3, 103, 255],
        ];
        for (index, want) in expected.into_iter().enumerate() {
            assert_eq!(sample(index), want, "sample {index} (RGBA order/position)");
        }
    }

    #[test]
    fn a_present_dump_before_the_device_is_a_logged_failure_that_writes_nothing() {
        // `dx12DumpSurfaceToPpm` is exported before `dx12CreateDevice` runs and the bench capture
        // treats `false` as "fall back to the screenshot": the state path must return an error and
        // must not leave a file behind, never panic.
        let path = std::env::temp_dir().join(format!(
            "redstone-present-dump-missing-device-{}.ppm",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let path_text = path.to_str().expect("utf-8 temp path").to_owned();
        let error = dump_surface_to_ppm(1, &path_text).expect_err("no device/session");
        assert!(
            matches!(
                error,
                BridgeError::NotInitialized | BridgeError::UnknownHandle { .. }
            ),
            "unexpected dump error before the device: {error}"
        );
        assert!(
            !path.exists(),
            "a failed dump must not create the destination file"
        );
    }

    #[test]
    fn the_hdr_status_line_never_claims_hdr_when_the_surface_is_sdr() {
        // hdr=0 is the oracle's exact wording and ignores the surface/display entirely.
        assert_eq!(hdr_status_line(&HdrConfig::OFF, None), "HDR: off (hdr=0)");
        // hdr=2 on an SDR panel: the effective format is what proves the transfer function.
        let forced = HdrConfig::new(HdrMode::Force, 203);
        let line = hdr_status_line(
            &forced,
            Some((SwapChainFormat::Sdr, Err("no DXGI output".to_owned()))),
        );
        assert!(line.contains("mode=2"), "{line}");
        assert!(line.contains("paperWhite=203 nits"), "{line}");
        assert!(line.contains("fmt=28 hdr=0"), "{line}");
        assert!(line.contains("display not probed yet"), "{line}");
        // An active HDR10 swapchain reports ACTIVE, the panel peak and hdr=1.
        let output = HdrOutput {
            valid: true,
            hdr_active: true,
            color_space: 12,
            min_luminance: 0.05,
            max_luminance: 1000.0,
            max_full_frame_luminance: 600.0,
            desktop_rect: (0, 0, 1920, 1080),
            primary: true,
        };
        let line = hdr_status_line(
            &HdrConfig::new(HdrMode::Auto, 400),
            Some((SwapChainFormat::Hdr10, Ok(output))),
        );
        assert!(line.contains("mode=1 ACTIVE"), "{line}");
        assert!(line.contains("panel peak=1000 nits"), "{line}");
        assert!(
            line.contains("colourSpace=12 (RGB_FULL_G2084_NONE_P2020"),
            "{line}"
        );
        assert!(line.contains("paperWhite=400 nits"), "{line}");
        assert!(line.contains("fmt=24 hdr=1"), "{line}");
        // Before the first surface there is no format to report; the line still says so.
        let line = hdr_status_line(&forced, None);
        assert!(line.contains("no surface"), "{line}");
        assert!(!line.contains("fmt="), "{line}");
    }

    #[test]
    fn cas_is_requested_only_for_mode_one_with_a_positive_sharpness() {
        assert!(!sharpen_requested(UpscaleParams::default()));
        assert!(!sharpen_requested(UpscaleParams {
            mode: 1,
            sharpness: 0.0
        }));
        assert!(!sharpen_requested(UpscaleParams {
            mode: 0,
            sharpness: 1.0
        }));
        assert!(sharpen_requested(UpscaleParams {
            mode: 1,
            sharpness: 0.01
        }));
        assert!(sharpen_requested(UpscaleParams {
            mode: 1,
            sharpness: 1.0
        }));
    }

    #[test]
    fn surface_handles_that_are_not_surfaces_name_the_actual_kind() {
        let mut surfaces = HandleTable::<Surface>::default();
        let objects = HandleTable::<Object>::default();
        let encoders = HandleTable::<CommandEncoder>::default();
        // `0` is never registered: the fallback error is "unknown", not a wrong kind.
        let error = match require_surface_mut(&mut surfaces, &objects, &encoders, 0) {
            Ok(_) => panic!("zero is not a registered surface"),
            Err(error) => error,
        };
        assert!(matches!(error, BridgeError::UnknownHandle { handle: 0 }));
        assert_eq!(surfaces.live(), 0);
    }

    #[test]
    fn pipeline_errors_separate_data_bugs_from_d3d12_failures() {
        // Data errors are thrown as IllegalStateException: the Java packer/descriptor is wrong.
        assert!(is_pipeline_data_error(&PipelineError::VertexFormat {
            index: 0,
            ordinal: 99
        }));
        assert!(is_pipeline_data_error(&PipelineError::DepthFormat {
            ordinal: 6
        }));
        assert!(is_pipeline_data_error(&PipelineError::DuplicateRegister {
            kind: "SRV",
            register: 3
        }));
        // A rejected PSO is an environment failure: the ABI contract is "return 0, skip it".
        assert!(!is_pipeline_data_error(
            &PipelineError::GraphicsPipelineState {
                variant: "withDepth",
                hr: 0x8007_0057,
                key: "k".to_owned()
            }
        ));
        // A malformed descriptor carries the export name and the field's byte offset.
        let error = BridgeError::PipelineDesc {
            source: crate::graphics::PipelineBuildError::Desc {
                offset: 12,
                message: "vsLen is -7".to_owned(),
            },
        };
        assert_eq!(
            error.to_string(),
            "dx12CreateGraphicsPipeline: descriptor at byte 12: vsLen is -7"
        );
    }

    #[test]
    fn compute_shader_compilation_uses_cs_5_1_and_bad_hlsl_returns_zero() {
        // A minimal structured-buffer compute shader: the P69 shape (one UAV, no SRV/constants).
        let good = b"RWStructuredBuffer<uint> OutValue : register(u0);\n\
                     [numthreads(1, 1, 1)]\n\
                     void main(uint3 id : SV_DispatchThreadID) { OutValue[id.x] = 7u; }\n";
        let dxbc = crate::graphics::compile_compute(good).expect("cs_5_1 compile");
        assert_eq!(&dxbc[..4], b"DXBC", "D3DCompile produces DXBC for cs_5_1");
        let bad = crate::graphics::compile_compute(b"this is not hlsl").expect_err("bad HLSL");
        assert!(
            bad.to_string().contains("D3DCompile cs_5_1"),
            "the error names the frozen compute profile: {bad}"
        );

        // The ABI path is compile-before-session: a bad source returns 0 and creates no device,
        // so a shader-pack compile failure can never allocate a device as a side effect.
        let mut bridge = Bridge::default();
        assert_eq!(
            bridge
                .create_compute_pipeline(b"this is not hlsl", 0, 1, 0)
                .expect("a compile failure is the ABI's zero-handle path, not an Err"),
            0
        );
        assert!(
            bridge.session.is_none(),
            "compiling before the session keeps a bad shader from creating a device"
        );
        // Count validation also runs before the session/compile: the oracle's 60-binding cap
        // and 64-DWORD root-constant budget are data errors, not GPU work.
        assert_eq!(
            bridge
                .create_compute_pipeline(good, 31, 30, 0)
                .expect("the 60-binding cap is a zero-handle path"),
            0
        );
        assert_eq!(
            bridge
                .create_compute_pipeline(good, 0, 1, 65)
                .expect("the 64-DWORD budget is a zero-handle path"),
            0
        );
        assert!(bridge.session.is_none());
    }

    // -- render pass / draw decoding ---------------------------------------

    #[test]
    fn the_full_attachment_rect_becomes_no_render_area_and_a_sub_rect_the_scissor() {
        // The exact shape `Dx12CommandEncoderBackend.createRenderPass` passes: viewport only,
        // scissor comes from dx12SetScissor afterwards.
        assert_eq!(render_area_for([0, 0, 854, 480], (854, 480)), None);
        // A rect larger than the attachment is the same "full attachment" case.
        assert_eq!(render_area_for([0, 0, 1024, 512], (854, 480)), None);
        // A genuine sub-rectangle becomes the pass scissor.
        let rect = render_area_for([0, 0, 32, 32], (64, 64)).expect("sub-rect scissor");
        assert_eq!(
            (rect.x(), rect.y(), rect.width(), rect.height()),
            (0, 0, 32, 32)
        );
        let rect = render_area_for([8, 16, 32, 16], (64, 64)).expect("offset scissor");
        assert_eq!(
            (rect.x(), rect.y(), rect.width(), rect.height()),
            (8, 16, 32, 16)
        );
        // Not inside the attachment: clamped to the full attachment, never a failed pass.
        assert_eq!(render_area_for([60, 60, 16, 16], (64, 64)), None);
        // Degenerate/negative rects fall back to the full attachment too.
        assert_eq!(render_area_for([0, 0, 0, 0], (64, 64)), None);
        assert_eq!(render_area_for([-4, 0, 16, 16], (64, 64)), None);
    }

    #[test]
    fn the_scissor_is_clamped_like_the_d3d12_runtime() {
        let rect = scissor_from_java([10, 20, 30, 40]).expect("plain rect");
        assert_eq!(
            (rect.x(), rect.y(), rect.width(), rect.height()),
            (10, 20, 30, 40)
        );
        // A negative origin is clamped to the target edge (D3D12 clamps the scissor itself).
        let rect = scissor_from_java([-4, 10, 20, 20]).expect("clamped rect");
        assert_eq!(
            (rect.x(), rect.y(), rect.width(), rect.height()),
            (0, 10, 16, 20)
        );
        let rect = scissor_from_java([10, -5, 20, 20]).expect("clamped top");
        assert_eq!(
            (rect.x(), rect.y(), rect.width(), rect.height()),
            (10, 0, 20, 15)
        );
        // A rect that clamps to nothing is an empty scissor: D3D12 would clip every fragment.
        assert_eq!(scissor_from_java([-40, 0, 20, 20]), None);
        assert_eq!(scissor_from_java([0, 0, 0, 5]), None);
        assert_eq!(scissor_from_java([0, 0, 5, -5]), None);
    }

    #[test]
    fn an_empty_clear_region_is_the_oracles_no_op() {
        // The oracle returned `true` without recording anything for w <= 0 || h <= 0.
        assert!(
            clear_region([0, 0, 0, 16], "clear")
                .expect("no-op")
                .is_none()
        );
        assert!(
            clear_region([8, 8, 16, -1], "clear")
                .expect("no-op")
                .is_none()
        );
        let rect = clear_region([8, 8, 16, 16], "clear")
            .expect("region")
            .expect("some rect");
        assert_eq!(
            (rect.x(), rect.y(), rect.width(), rect.height()),
            (8, 8, 16, 16)
        );
        // A negative origin is a caller bug: fail with the field name instead of wrapping.
        let error = clear_region([-8, 0, 16, 16], "clear").expect_err("negative x");
        assert!(
            error.to_string().contains("x must not be negative"),
            "{error}"
        );
    }

    #[test]
    fn push_binding_ordinals_match_the_oracle_switch() {
        assert_eq!(push_binding_kind(0), Some(PushBindingKind::ConstantBuffer));
        for ordinal in [1, 3, 4, 7] {
            assert_eq!(
                push_binding_kind(ordinal),
                Some(PushBindingKind::Texture),
                "type {ordinal} is a texture SRV in the oracle switch"
            );
        }
        assert_eq!(push_binding_kind(2), Some(PushBindingKind::TexelBuffer));
        assert_eq!(push_binding_kind(5), Some(PushBindingKind::StorageBuffer));
        assert_eq!(
            push_binding_kind(6),
            Some(PushBindingKind::StructuredBuffer)
        );
        // 8+ and negatives were "unknown binding type" in the oracle's default branch.
        assert_eq!(push_binding_kind(-1), None);
        assert_eq!(push_binding_kind(8), None);
        assert_eq!(push_binding_kind(99), None);
    }

    #[test]
    fn a_structured_binding_needs_a_positive_stride() {
        assert_eq!(push_stride(16).expect("stride").get(), 16);
        assert_eq!(push_stride(1).expect("stride").get(), 1);
        let error = push_stride(0).expect_err("zero stride");
        assert!(error.to_string().contains("must be a positive byte count"));
        assert!(push_stride(-4).is_err());
        assert!(push_stride(i32::MIN).is_err());
    }

    #[test]
    fn negative_draw_counts_are_named_in_the_error() {
        // The oracle cast every count to UINT; a negative one wrapped to ~4 billion and hung the
        // GPU. The boundary names the field instead (a documented deviation).
        for (field, value) in [
            ("vertexCount", -1),
            ("indexCount", -1),
            ("instanceCount", -1),
            ("firstVertex", -1),
        ] {
            let error = non_negative_u32(field, value).expect_err("negative count");
            assert!(error.to_string().contains(field), "{error}");
        }
        assert_eq!(non_negative_u32("indexCount", 0).expect("zero is legal"), 0);
    }

    // -- HUD overlay -------------------------------------------------------

    #[test]
    fn hud_overlay_state_tracks_set_clear_and_destroy() {
        let mut hud = HudOverlayState::default();
        assert_eq!(hud.handle(), None, "no overlay until Java pushes one");
        assert_eq!(hud.size(), (0, 0));

        // A first push changes the state; repeating it does not (the oracle logs on change only).
        assert!(hud.set(0x0000_0001_0000_0005, 1280, 720));
        assert_eq!(hud.handle(), Some(0x0000_0001_0000_0005));
        assert_eq!(hud.size(), (1280, 720));
        assert!(!hud.set(0x0000_0001_0000_0005, 1280, 720));
        // A resize within the same target re-logs (the size is part of the change check).
        assert!(hud.set(0x0000_0001_0000_0005, 1920, 1080));

        // Destroying a *different* texture must not clear the overlay.
        assert!(!hud.clear_if(0x0000_0002_0000_0007));
        assert_eq!(hud.handle(), Some(0x0000_0001_0000_0005));
        // Destroying the pushed GUI target does, so the frame presents the world only.
        assert!(hud.clear_if(0x0000_0001_0000_0005));
        assert_eq!(hud.handle(), None);
        assert_eq!(hud.size(), (0, 0));
        assert!(!hud.clear(), "clearing twice reports no transition");

        // A fresh push after the clear re-arms the overlay.
        assert!(hud.set(0x0000_0003_0000_0009, 640, 480));
        assert!(hud.clear(), "tex=0 clears an armed overlay");
        assert_eq!(hud.handle(), None);
    }

    #[test]
    fn hud_composite_counters_and_skip_reasons_are_logged_once_each() {
        let mut hud = HudOverlayState::default();
        hud.set(0x0000_0001_0000_0005, 1280, 720);
        // The oracle's gHudCompositeOk: every recorded composite bumps the counter, and the
        // evidence line is emitted for #1..#3 and then every 600th.
        assert_eq!(hud.note_composite(), 1);
        assert_eq!(hud.note_composite(), 2);
        let mut logged = 0;
        for _ in 3..=1200 {
            let count = hud.note_composite();
            if count <= 3 || count % 600 == 0 {
                logged += 1;
            }
        }
        assert_eq!(logged, 3, "#3, #600 and #1200 pass the log filter");

        // gHudLastError: the same reason logs once, a changed reason logs again.
        assert!(hud.note_skip("stale handle"));
        assert!(!hud.note_skip("stale handle"));
        assert!(hud.note_skip("pso unavailable"));
        assert!(!hud.note_skip("pso unavailable"));
        // A rejected push uses the same per-distinct-reason rule.
        assert!(hud.note_reject("stale handle"));
        assert!(!hud.note_reject("stale handle"));
        assert!(hud.note_reject("resource handle 0x1 is a buffer, not a texture"));
    }

    #[test]
    fn a_hud_overlay_push_before_a_device_is_ignored_and_never_creates_a_session() {
        // `Dx12HudTarget.pushOverlay` runs before `dx12CreateDevice` only if Java is broken, but
        // the export is a per-frame `void` call: it must not create a device or panic.
        let mut bridge = Bridge::default();
        bridge.set_hud_overlay(0x0000_0001_0000_0005, 1280, 720);
        assert!(bridge.session.is_none(), "a push never creates the session");
        bridge.set_hud_overlay(0, 0, 0);
        assert!(bridge.session.is_none());
        // Negative extents are clamped, not thrown (the ABI's int is advisory evidence only).
        assert_eq!(clamp_hud_extent(-1), 0);
        assert_eq!(clamp_hud_extent(0), 0);
        assert_eq!(clamp_hud_extent(1280), 1280);
    }

    #[test]
    #[ignore = "GPU lease required: creates the session device and dispatches real rays"]
    fn the_session_dxr_smoke_export_path_returns_a_pass_line() {
        // The ABI path without a JVM: `dx12CreateDevice` then `dx12RunDxrSmokeTest` (the bridge
        // only wraps this string in `env.new_string`). Proves the session device — not just a
        // standalone probe device — runs the W4.0 path, and pins the returned line's contract.
        let _probe = ProbeSession::create();
        let line = dxr_smoke_test();
        println!("{line}");
        assert!(line.starts_with("DXR smoke: hit="), "{line}");
        assert!(line.contains("event=PASS"), "{line}");
        assert!(line.contains("hit=2048"), "{line}");
        assert!(line.contains("miss=2048"), "{line}");
    }

    /// One packed section with a single quad (two triangles): face record + 128 B palette entry.
    fn synthetic_packed_section() -> Vec<u8> {
        let mut bytes = vec![0u8; 32 + 128];
        let packed = 7u32 | (7u32 << 8) | (7u32 << 16);
        bytes[0..4].copy_from_slice(&packed.to_le_bytes());
        bytes[4..8].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        bytes[8..12].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        let corners = [
            [0.0f32, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 0.0, 1.0],
        ];
        for (corner, xyz) in corners.into_iter().enumerate() {
            let base = 32 + corner * 32;
            for (axis, value) in xyz.into_iter().enumerate() {
                let offset = base + axis * 4;
                bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
            }
            bytes[base + 20..base + 24].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        }
        bytes
    }

    /// Three packed faces sharing one baked palette entry (the ABI glass test needs the
    /// `vertexCount >= 3` gate). The face base is (0,0,0), so every face lands in cell 0.
    fn synthetic_three_face_section() -> (Vec<u8>, Vec<u8>) {
        let mut solid = vec![0u8; 3 * 32 + 128];
        let packed = 7u32 | (7u32 << 8) | (7u32 << 16);
        for face in 0..3 {
            let base = face * 32;
            solid[base..base + 4].copy_from_slice(&packed.to_le_bytes());
            solid[base + 4..base + 8].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
            solid[base + 8..base + 12].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
            solid[base + 20..base + 24].copy_from_slice(&0u32.to_le_bytes());
        }
        let palette = 3 * 32;
        let corners = [
            [0.0f32, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 0.0, 1.0],
        ];
        for (corner, xyz) in corners.into_iter().enumerate() {
            let base = palette + corner * 32;
            for (axis, value) in xyz.into_iter().enumerate() {
                let offset = base + axis * 4;
                solid[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
            }
            solid[base + 20..base + 24].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        }
        let water = solid[..3 * 32].to_vec();
        (solid, water)
    }

    #[test]
    #[ignore = "GPU lease required: creates the session device and records BLAS/TLAS builds"]
    fn the_rt_scene_export_path_uploads_builds_and_clears() {
        // The ABI path without a JVM: `dx12CreateDevice` -> `dx12CreateCommandEncoder` ->
        // `dx12BeginCommandList` -> `dx12RtUpdateSection` -> `dx12RtBuildScene` ->
        // `dx12EndCommandList` -> `dx12Submit`/`dx12WaitForFence` -> `dx12RtStats`, then remove and
        // clear. The bridge's direct-ByteBuffer marshalling is the only untested layer (JVM-only);
        // everything below it is the exact code the export calls.
        let _probe = ProbeSession::create();
        let encoder = create_command_encoder().expect("command encoder");
        begin_command_list(encoder, None).expect("begin list");
        let bytes = synthetic_packed_section();
        let upload = SectionUpload {
            key: redstone_rt::scene::RtKey::new(1, 0),
            cx: 0,
            cy: 1,
            cz: 2,
            vertex_bytes: &bytes,
            vertex_stride: 32,
            vertex_count: (bytes.len() / 32) as i32,
            index_bytes: &[0u8; 6],
            index_count: 3,
            index32: false,
        };
        assert!(rt_update_section(upload).expect("update section"));
        assert!(rt_build_scene(encoder).expect("build scene"));
        end_command_list(encoder).expect("end list");
        let value = submit(encoder).expect("submit");
        assert!(
            wait_for_fence(encoder, value, 5_000_000_000).expect("fence wait"),
            "the scene build submission must complete"
        );
        let stats = rt_stats();
        println!("rt stats: {stats}");
        assert!(stats.contains("sections=1"), "{stats}");
        assert!(stats.contains("built=1"), "{stats}");
        assert!(stats.contains("tris=2"), "{stats}");
        assert!(stats.contains("tlas=yes"), "{stats}");
        // Remove drops the node's layers; a second remove is a no-op; clear empties the scene.
        assert!(rt_remove_section(1).expect("remove"));
        assert!(!rt_remove_section(1).expect("second remove"));
        rt_clear_scene().expect("clear");
        assert_eq!(rt_stats(), "sections=0 built=0 tris=0 tlas=no");
        destroy_command_encoder(encoder);
    }

    #[test]
    #[ignore = "GPU lease required: creates the session device and the authored mask RTPSO"]
    fn the_mask_export_path_builds_the_authored_pipeline() {
        // The ABI path without a JVM: `dx12CreateDevice` -> `dx12RtSetSunCone` ->
        // `dx12RtEnsurePipeline` (twice, then a live cone change) -> `dx12CreateTexture` ->
        // `dx12RtMaskStats` -> an unknown-handle rejection. Proves the shipped RTPSO comes from
        // the build-time artifact and the readback summary reaches the export unchanged.
        let _probe = ProbeSession::create();
        rt_set_sun_cone(0.267, 4).expect("set sun cone");
        assert!(
            rt_ensure_pipeline().expect("ensure pipeline"),
            "the authored RTPSO must build from the catalog artifact"
        );
        assert!(
            rt_ensure_pipeline().expect("ensure again"),
            "same config is a no-op"
        );

        // A live rt_sun_angle/rt_samples change rebuilds the RTPSO (and retires the old one).
        rt_set_sun_cone(1.5, 2).expect("change sun cone");
        assert!(rt_ensure_pipeline().expect("rebuild pipeline"));

        // RGBA16F 64x64, TEXTURE_BINDING|UAV: the Java mask target's shape (`GpuFormat`
        // ordinal 43; 42 is RGB16_FLOAT and the readback rejects it on purpose — see
        // `FMT_RGBA16_FLOAT`).
        let visibility =
            create_texture(36, FMT_RGBA16_FLOAT, 64, 64, 1, 1).expect("visibility texture");
        let summary = rt_mask_stats(visibility, "mask-abi", "test")
            .expect("mask stats")
            .expect("the readback must produce a summary");
        println!("mask stats: {summary}");
        for needle in ["min=", "mean=", "max=", "penumbra=", "missProbe=", "wrote "] {
            assert!(summary.contains(needle), "missing {needle}: {summary}");
        }
        // Shipped-profile regression (2026-12-14): the bench samples on the client tick while
        // the bridge's deferred async-submit encoder is still flagged open. The readback owns
        // its own allocator/list and queue-fence wait, so it must succeed with an open encoder
        // too; a blanket `is_open` guard used to reject every mask readback in that state and
        // left all maskRaw/maskHand/maskResolved series empty.
        let encoder = create_command_encoder().expect("command encoder");
        begin_command_list(encoder, None).expect("begin");
        let open_list_summary = rt_mask_stats(visibility, "mask-abi-open", "test")
            .expect("mask stats with an open encoder")
            .expect("an open bridge encoder must not skip the mask readback");
        assert!(
            open_list_summary.contains("mean="),
            "missing summary: {open_list_summary}"
        );
        end_command_list(encoder).expect("end list");
        let value = submit(encoder).expect("submit");
        assert!(
            wait_for_fence(encoder, value, 5_000_000_000).expect("fence wait"),
            "the open-list readback submission must complete"
        );
        destroy_command_encoder(encoder);
        // An unknown handle is an error at this layer (the export turns it into `null`, not a
        // throw).
        let rejection = rt_mask_stats(0, "mask-abi", "bad");
        assert!(
            rejection.map(|value| value.is_none()).unwrap_or(true),
            "handle 0 must not produce a summary"
        );

        let log = std::fs::read_to_string(redstone_diag::log_path()).unwrap_or_default();
        assert!(
            log.contains("rt-shadow RTPSO ready: shader=authored-hlsl spp=4 sunAngle=0.27deg"),
            "the ABI ensure must log the oracle's RTPSO line"
        );
        assert!(log.contains("rootSig=b0/t0/t1/u0"));
        assert!(log.contains("rt-shadow sun cone: rt_sun_angle=1.50deg rt_samples=2"));
        assert!(log.contains("sun-cone params changed"));
    }

    #[test]
    #[ignore = "GPU lease required: creates the session device and the radiance/reflection RTPSOs"]
    fn the_radiance_and_reflection_export_path_creates_pipelines_and_stats() {
        // ABI path without a JVM: `dx12CreateDevice` -> `dx12RtxLightingConfigure(1)` ->
        // `dx12RtDispatchRadiance` / `dx12RtDispatchReflections` (pipeline creation runs first;
        // with no scene TLAS the pass is skip-logged and the export returns false) ->
        // `dx12RtRadianceStats` / `dx12RtReflectionStats` (5-band readback). Proves the exports,
        // the ship artifact provenance and the skip/log contract at the ABI layer.
        let _probe = ProbeSession::create();
        rt_set_lighting_mode(true).expect("lighting mode");
        let encoder = create_command_encoder().expect("command encoder");
        begin_command_list(encoder, None).expect("begin");
        // The four colour targets are the Java driver's RGBA16F UAVs (`GpuFormat` 43).
        let radiance = create_texture(36, FMT_RGBA16_FLOAT, 64, 64, 1, 1).expect("radiance target");
        let reference =
            create_texture(36, FMT_RGBA16_FLOAT, 64, 64, 1, 1).expect("reference target");
        let reflection =
            create_texture(36, FMT_RGBA16_FLOAT, 64, 64, 1, 1).expect("reflection target");
        let colour = create_texture(36, FMT_RGBA16_FLOAT, 64, 64, 1, 1).expect("scene colour");
        let depth = create_texture(4, FMT_R32_FLOAT, 64, 64, 1, 1).expect("depth texture");
        let depth_view = create_texture_view(depth, 0, 1).expect("depth view");
        let uniforms =
            create_buffer(BufferUsage::UPLOAD.raw() as i32, 512).expect("uniform buffer");
        // No TLAS yet: pipeline creation runs, then the pass is skip-logged (`false`).
        assert!(
            !rt_dispatch_radiance(
                encoder, depth_view, radiance, reference, uniforms, 0, 64, 64, 8.0, 0.0, 8.0
            )
            .expect("radiance dispatch")
        );
        assert!(
            !rt_dispatch_reflections(
                encoder, depth_view, reflection, colour, uniforms, 0, 64, 64, 8.0, 5.0, -2.0
            )
            .expect("reflection dispatch")
        );
        end_command_list(encoder).expect("end list");
        let value = submit(encoder).expect("submit");
        assert!(
            wait_for_fence(encoder, value, 5_000_000_000).expect("fence wait"),
            "the skip-only submission must complete"
        );
        let radiance_summary = rt_radiance_stats(radiance, "rt-lighting", "abi")
            .expect("radiance stats")
            .expect("radiance summary");
        println!("radiance stats: {radiance_summary}");
        assert!(radiance_summary.contains("5-band"));
        let reflection_summary = rt_reflection_stats(reflection, "rt-reflection", "abi")
            .expect("reflection stats")
            .expect("reflection summary");
        println!("reflection stats: {reflection_summary}");
        assert!(reflection_summary.contains("5-band"));
        let rejection = rt_radiance_stats(0, "tag", "label");
        assert!(
            rejection.map(|value| value.is_none()).unwrap_or(true),
            "handle 0 must not produce a summary"
        );

        // Same shipped-profile open-encoder case as the mask probe: the five-band readback
        // must not be gated on the bridge's deferred-submit `is_open()` flag.
        let encoder = create_command_encoder().expect("command encoder");
        begin_command_list(encoder, None).expect("begin");
        let open_radiance = rt_radiance_stats(radiance, "rt-lighting-open", "abi")
            .expect("radiance stats with open encoder")
            .expect("open bridge encoder must not skip radiance stats");
        assert!(open_radiance.contains("5-band"), "{open_radiance}");
        let open_reflection = rt_reflection_stats(reflection, "rt-reflection-open", "abi")
            .expect("reflection stats with open encoder")
            .expect("open bridge encoder must not skip reflection stats");
        assert!(open_reflection.contains("5-band"), "{open_reflection}");
        end_command_list(encoder).expect("end list");
        let value = submit(encoder).expect("submit");
        assert!(
            wait_for_fence(encoder, value, 5_000_000_000).expect("fence wait"),
            "the open-list band-stats submission must complete"
        );
        destroy_command_encoder(encoder);

        let log = std::fs::read_to_string(redstone_diag::log_path()).unwrap_or_default();
        for needle in [
            "[rt-lighting] radiance RTPSO ready: shader=authored-hlsl",
            "rootSig=b0/t0/t1/u0,u1/t2,t3",
            "[rt-lighting] dispatch skipped #",
            "[rt-lighting] radiance band stats:",
            "[rt-reflection] RTPSO ready: shader=authored-hlsl",
            "rootSig=b0/t0/t1/t2,t3/u0",
            "[rt-reflection] dispatch skipped #",
            "[rt-reflection] band stats:",
        ] {
            assert!(log.contains(needle), "dll-diag.log is missing {needle:?}");
        }
        destroy_command_encoder(encoder);
    }

    #[test]
    fn the_glass_export_rejects_bad_input_and_reports_empty_coverage() {
        let identity: [f32; 16] = [
            1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
        ];
        assert_eq!(rt_glass_mask(identity, 0, 16), -1);
        assert_eq!(rt_glass_mask(identity, 16, -1), -1);
        assert_eq!(
            rt_glass_mask(identity, 8, 8),
            0,
            "empty set has no coverage"
        );
        let mut broken = identity;
        broken[0] = f32::NAN;
        assert_eq!(rt_glass_mask(broken, 8, 8), -1);
    }

    #[test]
    #[ignore = "GPU lease required: records the W4.7 guide dispatch and the W4.8 two-pass denoise"]
    fn the_gbuffer_and_hand_export_paths_record_the_compute_passes() {
        // ABI path without a JVM: `dx12CreateDevice` -> `dx12RtGbufferConfigure(true)` ->
        // `dx12RtGbufferFrame` -> `dx12RtHandDenoiseConfigure(true, 60)` ->
        // `dx12RtHandDenoiseDispatch` -> `dx12RtGbufferStatus` / `dx12RtHandDenoiseStatus`.
        // No scene TLAS exists, so the G-buffer has no remembered depth: the pass still records
        // (all-sky guides) and the status line reports `depth=MISSING`, which is the honest
        // wiring proof this test pins.
        let _probe = ProbeSession::create();
        let mut camera = [0.0f32; redstone_rt::gbuffer::CAMERA_BLOCK_FLOATS];
        // Orthographic world->clip, column-major, as `buildCameraBlock` writes JOML matrices.
        let view_proj: [f32; 16] = [
            1.0 / 16.0,
            0.0,
            0.0,
            0.0,
            0.0,
            1.0 / 16.0,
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
            16.0, 0.0, 0.0, 0.0, 0.0, 16.0, 0.0, 0.0, 0.0, 0.0, 100.0, 0.0, 0.0, 0.0, -50.0, 1.0,
        ];
        camera[0..16].copy_from_slice(&view_proj);
        camera[16..32].copy_from_slice(&inv_view_proj);
        camera[32..48].copy_from_slice(&view_proj);
        camera[83] = 0.0;
        camera[84] = 0.0;
        camera[85] = 1.0;

        rt_gbuffer_configure(true).expect("gbuffer configure");
        rt_hand_denoise_configure(true, 60).expect("hand configure");
        // TEXTURE_BINDING (4): colour/visibility/water are SRVs in this pass. The visibility
        // mask is the Java driver's RGBA16F (`GpuFormat` 43); `rt-hand` rejects 42 on purpose.
        let colour = create_texture(4, FMT_RGBA16_FLOAT, 64, 64, 1, 1).expect("colour");
        let visibility = create_texture(4, FMT_RGBA16_FLOAT, 64, 64, 1, 1).expect("visibility");
        let water = create_texture(4, FMT_R32_FLOAT, 64, 64, 1, 1).expect("water mask");
        // TEXTURE_BINDING | UAV (36): the Java hand target is R16_FLOAT with UAV usage.
        let hand = create_texture(36, FMT_R16_FLOAT, 64, 64, 1, 1).expect("hand target");

        // W4.10 ABI: block table, node grid, lookups and the light store.
        rt_materials_set(&[7], &[0.2, 0.4, 0.6], &[4]).expect("materials set");
        let mut ids = vec![0i32; redstone_rt::materials::GRID_CELLS];
        ids[0] = 7;
        rt_section_materials(0, &ids).expect("section materials");
        assert_eq!(rt_materials_count(), 1, "one table row");
        assert_eq!(rt_material_sections(), 1, "one grid");
        assert_eq!(rt_material_at(0, 0, 0), 7);
        let albedo = rt_material_albedo_at(0, 0, 0);
        assert_eq!(albedo[3], 1.0, "table row found");
        assert!((albedo[0] - 0.2).abs() < 1e-6);
        rtx_lights_configure(true, 256).expect("lights configure");
        rtx_lights_set(1, &[1.0, 2.0, 3.0, 1.0, 0.5, 0.25, 1.0, 8.0]).expect("lights set");
        assert_eq!(rtx_lights_count(), 1, "one stored light");

        let encoder = create_command_encoder().expect("command encoder");
        begin_command_list(encoder, None).expect("begin");
        assert!(
            rt_gbuffer_frame(encoder, colour, visibility, water, &camera, 64, 64)
                .expect("gbuffer frame"),
            "the guide dispatch must record"
        );
        assert!(
            rt_hand_denoise_dispatch(encoder, visibility, hand, &camera, 64, 64)
                .expect("hand dispatch"),
            "the two-pass denoise must record"
        );
        end_command_list(encoder).expect("end list");
        let value = submit(encoder).expect("submit");
        assert!(
            wait_for_fence(encoder, value, 5_000_000_000).expect("fence wait"),
            "the compute submission must complete"
        );

        // W4.10 glass: a SOLID section caches the palette, the TRANSLUCENT upload gets classified
        // against the grid uploaded above, and the CPU raster must find coverage.
        let (solid, water) = synthetic_three_face_section();
        assert!(
            rt_update_section(SectionUpload {
                key: redstone_rt::scene::RtKey::new(0, 0),
                cx: 0,
                cy: 0,
                cz: 0,
                vertex_bytes: &solid,
                vertex_stride: 32,
                vertex_count: (solid.len() / 32) as i32,
                index_bytes: &[0u8; 6],
                index_count: 3,
                index32: false,
            })
            .expect("solid section for the glass palette"),
            "the SOLID section must be accepted"
        );
        assert!(
            rt_update_section(SectionUpload {
                key: redstone_rt::scene::RtKey::new(0, 2),
                cx: 0,
                cy: 0,
                cz: 0,
                vertex_bytes: &water,
                vertex_stride: 32,
                vertex_count: (water.len() / 32) as i32,
                index_bytes: &[0u8; 6],
                index_count: 3,
                index32: false,
            })
            .expect("translucent section"),
            "the TRANSLUCENT section must be accepted"
        );
        let glass_coverage = rt_glass_mask(view_proj, 64, 64);
        println!("glass coverage: {glass_coverage}px of 64x64");
        assert!(
            glass_coverage > 0,
            "the material grid must classify the translucent faces (coverage {glass_coverage})"
        );
        assert_eq!(rt_material_at(0, 0, 0), 7);

        let gbuffer = rt_gbuffer_status();
        println!("gbuffer status: {gbuffer}");
        assert!(gbuffer.contains("gbuffer enabled=1"), "{gbuffer}");
        assert!(gbuffer.contains("frames=1"), "{gbuffer}");
        assert!(gbuffer.contains("depth=MISSING"), "{gbuffer}");
        assert!(gbuffer.contains("motion=MISSING"), "{gbuffer}");
        assert!(
            gbuffer.contains("labpbr=REAL(rows=1, glass=1)"),
            "{gbuffer}"
        );
        let hand_status = rt_hand_denoise_status();
        println!("hand status: {hand_status}");
        assert!(
            hand_status.contains("hand denoise enabled=1"),
            "{hand_status}"
        );
        assert!(hand_status.contains("frames=1"), "{hand_status}");
        assert!(hand_status.contains("radius=1 (3x3)"), "{hand_status}");

        // Disabling is idempotent and never creates a second device.
        rt_gbuffer_configure(false).expect("disable gbuffer");
        rt_hand_denoise_configure(false, 60).expect("disable hand");
        rtx_lights_configure(false, 256).expect("disable lights");
        assert_eq!(rtx_lights_count(), 0, "disabling clears the store");
        assert!(rt_gbuffer_status().contains("gbuffer enabled=0"));
        assert!(rt_hand_denoise_status().contains("hand denoise enabled=0"));

        let log = std::fs::read_to_string(redstone_diag::log_path()).unwrap_or_default();
        for needle in [
            "gbuffer: enabled=1 (automatic guide set",
            "gbuffer: first frame built 64x64",
            "hand denoise config: enabled=1 strength=0.60",
            "[rt-hand] first hand denoise dispatch: 64x64",
            "[rt-materials] table uploaded: entries=1",
            "[rt-materials] section grids: 1",
            "[dx12-rtx] lights config: enabled=1 max=256",
            "[dx12-rtx] lights buffer: count=1",
        ] {
            assert!(log.contains(needle), "dll-diag.log is missing {needle:?}");
        }
        destroy_command_encoder(encoder);
    }

    #[test]
    fn fsr4_without_a_device_is_inactive_and_never_creates_one() {
        // A fresh Bridge has no Session and no FSR4 context. Every availability/activation answer
        // must stay false without creating a device or a context.
        let mut bridge = Bridge::default();
        assert!(bridge.session.is_none());
        assert!(!bridge.fsr4_is_active());
        assert!(!bridge.fsr4_is_available());
        assert!(
            bridge.session.is_none(),
            "dx12Fsr4IsAvailable must not create a D3D12 device"
        );
        let status = bridge.fsr4_status();
        assert!(
            status.contains("not initialised") || status.contains("unavailable"),
            "{status}"
        );
        assert!(!status.contains("active=1"), "{status}");

        // The present path is deferred, not falsely successful.
        assert!(!bridge.fsr4_present(1, 2, 3, 4, 5, 857, 482));
    }

    #[test]
    fn ffx_provider_tuning_jni_protocol_clamps_clears_and_never_calls_without_overrides() {
        let mut bridge = Bridge::default();
        // Default state: no requested overrides, nothing pending, and no context claim.
        let fsr4_default = bridge.fsr4_status();
        assert!(
            fsr4_default.contains("pending_next_context=0"),
            "{fsr4_default}"
        );
        assert!(
            fsr4_default.contains("applied_to_current_context=(no context)"),
            "{fsr4_default}"
        );
        let rr_default = bridge.rt_denoise_status();
        assert!(
            rr_default.contains("pending_next_context=0"),
            "{rr_default}"
        );
        assert!(
            rr_default.contains("applied_to_current_context=(no context)"),
            "{rr_default}"
        );

        // FSR4 effect = 0, key 0 = velocity-factor. A finite value is clamped and stored.
        bridge.set_ffx_provider_tuning(0, 0, 2.0).unwrap();
        let status = bridge.fsr4_status();
        assert!(status.contains("velocity-factor=1.000000"), "{status}");
        assert!(status.contains("pending_next_context=1"), "{status}");
        assert!(
            status.contains("applied_to_current_context=(no context)"),
            "{status}"
        );
        assert!(
            bridge.session.is_none(),
            "pushing tuning must not create a D3D12 device or provider context"
        );
        // Repeating the same clamped value is not a new request.
        let before = bridge.fsr4_status();
        bridge.set_ffx_provider_tuning(0, 0, 5.0).unwrap();
        assert_eq!(bridge.fsr4_status(), before);
        // NaN is the JNI clear protocol and returns the key to provider-default (no override).
        bridge.set_ffx_provider_tuning(0, 0, f32::NAN).unwrap();
        assert!(bridge.fsr4.provider_tuning().is_empty());
        assert!(bridge.fsr4_status().contains("tuning_requested=off"));
        // Infinity and out-of-range keys are rejected without changing stored tuning.
        assert!(bridge.set_ffx_provider_tuning(0, 1, f32::INFINITY).is_err());
        assert!(bridge.set_ffx_provider_tuning(0, 5, 0.5).is_err());
        assert!(bridge.fsr4.provider_tuning().is_empty());

        // RayRegen effect = 1, key 1 = stability-bias; both the live and path-trace runtimes
        // receive it so a context created by either route honours the same settings.
        bridge.set_ffx_provider_tuning(1, 1, 0.75).unwrap();
        assert_eq!(bridge.rayregen.provider_tuning().len(), 1);
        assert_eq!(bridge.rayregen_path_trace.provider_tuning().len(), 1);
        let status = bridge.rt_denoise_status();
        assert!(status.contains("stability-bias=0.750000"), "{status}");
        assert!(status.contains("pending_next_context=1"), "{status}");
        // The RR debug depth-bounds key needs two floats and is rejected by this setter.
        assert!(bridge.set_ffx_provider_tuning(1, 6, 1.0).is_err());
        bridge.set_ffx_provider_tuning(1, 1, f32::NAN).unwrap();
        assert!(bridge.rayregen.provider_tuning().is_empty());
        assert!(bridge.rayregen_path_trace.provider_tuning().is_empty());
        // Unknown effect selector is rejected.
        assert!(bridge.set_ffx_provider_tuning(7, 0, 0.5).is_err());
        assert!(bridge.session.is_none());
    }

    #[test]
    fn ray_regen_without_a_device_is_inactive_and_never_creates_one() {
        let mut bridge = Bridge::default();
        assert!(bridge.session.is_none());
        let status = bridge.rt_denoise_status();
        assert!(
            status.starts_with("RayRegen: not initialized"),
            "an unprobed runtime must not claim readiness: {status}"
        );
        assert!(!status.contains("ready"), "{status}");
        // Java pushes the config before the device exists; that must be recorded, not rejected
        // and not turned into an implicit device/context.
        bridge.rt_denoise_set_config(true, 2, 25);
        assert!(
            bridge.session.is_none(),
            "dx12RtDenoiseConfigure must not create a D3D12 device"
        );
        assert!(!status.contains("ready"));
        assert!(bridge.rt_denoise_status().contains("not initialized"));
        // The smoke test is an offscreen probe; without a session it refuses honestly instead of
        // silently creating a device (unlike the frozen host's ensureDevice call).
        let smoke = bridge.rt_denoise_smoke_test();
        assert!(smoke.contains("not run"), "{smoke}");
        assert!(bridge.session.is_none());
        // No context exists, so the live-path `is_active` answer stays false even when enabled.
        assert!(!bridge.rayregen.is_active());
    }

    #[test]
    #[ignore = "GPU lease: creates a denoiser context and runs 16 synthetic dispatches"]
    fn ray_regen_smoke_test_runs_on_the_session_device_and_releases_its_context() {
        let mut bridge = Bridge::default();
        assert!(bridge.rt_denoise_smoke_test().contains("not run"));
        bridge.ensure_session().expect("D3D12 session");
        let line = bridge.rt_denoise_smoke_test();
        assert!(line.starts_with("RayRegen smoke: PASS"), "{line}");
        assert!(
            bridge.rayregen.provider().is_some(),
            "the probe must record the provider it created"
        );
        assert!(
            !bridge.rayregen.is_active(),
            "a synthetic probe must not leave a live context or a false active claim"
        );
        assert!(
            bridge.rt_denoise_status().contains("last synthetic probe"),
            "{}",
            bridge.rt_denoise_status()
        );
    }

    #[test]
    fn nrc_without_a_device_is_not_ready_and_never_creates_one() {
        let mut bridge = Bridge::default();
        assert!(bridge.session.is_none());
        let status = bridge.nrc_status();
        assert!(status.starts_with("NrcCache: not initialized"), "{status}");
        assert!(!status.contains("ready"), "{status}");
        assert!(!status.contains("active"), "{status}");

        // Java pushes the config before the device/window exists; it must be recorded, not
        // rejected, and must not create a session.
        bridge.nrc_set_config(NrcConfig {
            enabled: true,
            ..NrcConfig::default()
        });
        assert!(bridge.session.is_none());
        assert!(
            bridge.radiance_cache.config().enabled,
            "the push is recorded even without a device"
        );
        assert!(bridge.nrc_status().starts_with("NrcCache: not initialized"));

        // Prewarm/ensure need the session device: refuse honestly instead of creating one.
        assert!(!bridge.nrc_prewarm(640, 360));
        assert!(!bridge.nrc_ensure(640, 360));
        assert!(bridge.session.is_none());
        assert!(!bridge.radiance_cache.prewarm_pending());
        // A frame with no session/device answers false and cannot flip readiness.
        assert!(!bridge.nrc_frame(1, 2, 3, 4, 5, &[0.0f32; 86], 640, 360));
        assert!(!bridge.radiance_cache.is_ready());
        // Shutdown without a device or context is a no-op that still leaves an honest status.
        bridge.nrc_shutdown();
        let status = bridge.nrc_status();
        assert!(!status.contains("ready"), "{status}");
    }

    #[test]
    #[ignore = "GPU lease: creates the radiance-cache context (~20 s) and binds the five provider buffers"]
    fn nrc_prewarm_ensure_bind_contract_and_shutdown_on_the_session_device() {
        let mut bridge = Bridge::default();
        bridge.ensure_session().expect("D3D12 session");
        bridge.nrc_set_config(NrcConfig {
            enabled: true,
            ..NrcConfig::default()
        });
        assert!(
            bridge.nrc_prewarm(640, 360),
            "prewarm must start a worker for an enabled config with a size"
        );
        assert!(bridge.radiance_cache.prewarm_pending());
        // The status while compiling must say so, not claim readiness.
        let compiling = bridge.nrc_status();
        assert!(
            compiling.contains("compiling") || compiling.contains("context ready"),
            "unexpected compiling status: {compiling}"
        );
        assert!(!compiling.contains("provider/context/contract ready"));

        // Poll until the worker create + buffer allocation are done (the first create compiles the
        // provider's kernels; the frozen host measured ~20 s and this GPU measured ~18 s).
        let deadline = std::time::Instant::now() + Duration::from_secs(120);
        let mut ready = false;
        while std::time::Instant::now() < deadline {
            if bridge.nrc_ensure(640, 360) {
                ready = true;
                break;
            }
            if bridge.radiance_cache.last_error().is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        assert!(
            ready,
            "NRC never became ready: {} ({:?})",
            bridge.nrc_status(),
            bridge.radiance_cache.last_error()
        );
        let status = bridge.nrc_status();
        assert!(
            status.contains("provider/context/contract ready"),
            "{status}"
        );
        assert!(status.contains("live A-D frame path ready"), "{status}");
        assert!(status.contains("grid=320x180(57600)"), "{status}");
        // 640x360 resDiv 2 -> 57,600 grid; capacity 57,600*5/2 + 256 + 2048 = 146,304 (128-aligned).
        assert_eq!(bridge.radiance_cache.capacities(), (146_304, 2_048));
        // No TLAS in this synthetic session: the frame refuses honestly and readiness stays.
        assert!(!bridge.nrc_frame(1, 2, 3, 4, 5, &[0.0f32; 86], 640, 360));
        assert!(bridge.radiance_cache.is_ready());

        bridge.nrc_shutdown();
        assert!(!bridge.radiance_cache.is_ready());
        let status = bridge.nrc_status();
        assert!(!status.contains("ready"), "{status}");
        assert!(status.contains("no context"), "{status}");
    }

    #[test]
    fn amd_fg_without_a_swapchain_is_inactive_and_never_creates_a_device() {
        // The JNI config push must survive with no device (Java pushes before surface creation),
        // and every activation answer must stay false: no swapchain means not active.
        let mut bridge = Bridge::default();
        assert!(!bridge.amd_fg_is_active(), "default amd_fg is 0");
        bridge.amd_fg_set_config(true);
        assert!(bridge.framegen.effective_enabled(), "the latch is on");
        assert!(
            !bridge.amd_fg_is_active(),
            "a config push must never claim a live FG swapchain"
        );
        assert!(
            bridge.session.is_none(),
            "the JNI config/status path must not create a D3D12 device"
        );
        let status = bridge.amd_fg_status();
        assert!(
            status.contains("not initialised") || status.contains("unavailable"),
            "{status}"
        );
        assert!(!status.contains("ready"), "{status}");
        assert!(!status.contains("active=1"), "{status}");
        // Turning it off is the oracle's immediate shutdown path and is idempotent.
        bridge.amd_fg_set_config(false);
        assert!(!bridge.framegen.effective_enabled());
        assert!(!bridge.amd_fg_is_active());
        bridge.amd_fg_set_config(false);
        assert!(!bridge.amd_fg_is_active());
    }

    #[test]
    fn amd_fg_gate_and_legacy_params_are_recorded_honestly() {
        let mut bridge = Bridge::default();
        bridge.amd_fg_set_interp_gate_px(12);
        assert_eq!(bridge.framegen.config().interp_gate_px, 12.0);
        bridge.amd_fg_set_interp_gate_px(-5);
        assert_eq!(
            bridge.framegen.config().interp_gate_px,
            12.0,
            "a negative JNI gate is ignored, exactly like amdFgSetInterpGatePx"
        );
        bridge.amd_fg_set_legacy_params(1, 0.5);
        assert_eq!(bridge.framegen.legacy_params(), Some((1, 0.5)));
        assert!(
            !bridge.amd_fg_is_active(),
            "the legacy CPU interpolator is not an AMD FG context"
        );
    }

    #[test]
    fn disabling_amd_fg_with_a_live_swapchain_keeps_it_for_the_surface() {
        // A live FI swapchain belongs to the surface: turning the config off must disable
        // generation without destroying the swapchain under an in-flight Present. The real
        // shutdown happens on the next surface reconfigure.
        let mut bridge = Bridge::default();
        bridge.amd_fg_set_config(true);
        bridge.fg_surface = Some(0xABCD);
        bridge.amd_fg_set_config(false);
        assert!(!bridge.framegen.effective_enabled());
        assert!(!bridge.amd_fg_is_active());
        assert_eq!(
            bridge.fg_surface,
            Some(0xABCD),
            "the live swapchain owner must survive an amd_fg=0 push"
        );
    }

    #[test]
    fn the_upscale_param_push_is_recorded_clamped_and_drives_the_cas_predicate() {
        let mut bridge = Bridge::default();
        // Default is provider-neutral for both consumers: no CAS and no FSR4 sharpening.
        assert!(!sharpen_requested(bridge.upscale_params));
        assert!(!bridge.fsr4.config().enable_sharpening);
        assert_eq!(bridge.fsr4.config().sharpness, 0.0);
        bridge.set_upscale_params(1, 1.5);
        assert_eq!(
            bridge.upscale_params,
            UpscaleParams {
                mode: 1,
                sharpness: 1.0
            }
        );
        assert!(sharpen_requested(bridge.upscale_params));
        assert!(
            bridge.fsr4.config().enable_sharpening,
            "the same slider is mirrored into the FSR4 dispatch config"
        );
        assert_eq!(bridge.fsr4.config().sharpness, 1.0);
        bridge.set_upscale_params(0, -0.25);
        assert_eq!(
            bridge.upscale_params,
            UpscaleParams {
                mode: 0,
                sharpness: 0.0
            }
        );
        assert!(!sharpen_requested(bridge.upscale_params));
        assert!(!bridge.fsr4.config().enable_sharpening);
        assert_eq!(bridge.fsr4.config().sharpness, 0.0);
        // Mode 1 with the sharpness clamped to 0 is still no CAS (the oracle's `> 0.0f`).
        bridge.set_upscale_params(1, 0.0);
        assert!(!sharpen_requested(bridge.upscale_params));
        assert!(!bridge.fsr4.config().enable_sharpening);

        // The FSR4 half is independent of the fallback filter choice: a positive slider value
        // enables FSR4 sharpening even while the fallback CAS predicate is off (mode=0).
        bridge.set_upscale_params(0, 0.35);
        assert!(!sharpen_requested(bridge.upscale_params));
        assert!(bridge.fsr4.config().enable_sharpening);
        assert_eq!(bridge.fsr4.config().sharpness, 0.35);
        let status = bridge.fsr4_status();
        assert!(status.contains("sharpen=1 sharpness=0.35"), "{status}");
        assert!(
            status.contains("pending_next_context=0"),
            "sharpening is a live dispatch field, not a deferred provider override: {status}"
        );
        assert!(
            bridge.session.is_none(),
            "pushing sharpness must not create a D3D12 device or provider context"
        );

        // The FSR4 enable/quality push must not clobber the sharpening resolved from the
        // shared slider (there is no new ABI; dx12Fsr4SetConfig keeps its old signature).
        bridge.fsr4_set_config(true, 1);
        assert!(bridge.fsr4.config().enable_sharpening);
        assert_eq!(bridge.fsr4.config().sharpness, 0.35);
    }

    #[test]
    fn fsr4_present_inputs_record_every_push_and_log_only_when_the_inputs_change() {
        let mut bridge = Bridge::default();
        bridge.fsr4_set_present_inputs(0x11, 0, 857, 482);
        assert_eq!(
            bridge.fsr4_present_inputs,
            Fsr4PresentInputs {
                depth: 0x11,
                motion_vectors: 0,
                render_width: 857,
                render_height: 482,
                pushes: 1
            }
        );
        bridge.fsr4_set_present_inputs(0x11, 0, 857, 482);
        assert_eq!(
            bridge.fsr4_present_inputs.pushes, 2,
            "identical pushes are still counted"
        );
    }

    fn probe_window() -> HWND {
        use windows::Win32::Foundation::{HINSTANCE, LPARAM, LRESULT, WPARAM};
        use windows::Win32::Graphics::Gdi::HBRUSH;
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows::Win32::UI::WindowsAndMessaging::{
            CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, RegisterClassW, WNDCLASSW,
            WS_OVERLAPPEDWINDOW,
        };

        unsafe extern "system" fn probe_wndproc(
            hwnd: HWND,
            msg: u32,
            wparam: WPARAM,
            lparam: LPARAM,
        ) -> LRESULT {
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        let instance: HINSTANCE = unsafe { GetModuleHandleW(None) }
            .expect("GetModuleHandleW")
            .into();
        let class_name = windows::core::w!("RedstoneNativeFsr4Probe");
        let class = WNDCLASSW {
            style: windows::Win32::UI::WindowsAndMessaging::WNDCLASS_STYLES(0),
            lpfnWndProc: Some(probe_wndproc),
            hInstance: instance,
            hbrBackground: HBRUSH::default(),
            lpszClassName: class_name,
            ..Default::default()
        };
        let _ = unsafe { RegisterClassW(&class) };
        unsafe {
            CreateWindowExW(
                Default::default(),
                class_name,
                windows::core::w!("Redstone native FSR4 probe"),
                WS_OVERLAPPEDWINDOW,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                128,
                128,
                None,
                None,
                Some(instance),
                None,
            )
            .expect("CreateWindowExW")
        }
    }

    fn destroy_probe_window(window: HWND) {
        use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;
        let _ = unsafe { DestroyWindow(window) };
    }

    fn probe_camera_block() -> Vec<f32> {
        let mut data = vec![0.0f32; redstone_ffx::capture::CAPTURE_FLOAT_COUNT];
        let identity = [
            1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
        ];
        for block in 0..5 {
            data[block * 16..block * 16 + 16].copy_from_slice(&identity);
        }
        data[83] = 0.0;
        data[84] = 1.0;
        data[86] = 1.0;
        data[89] = 0.0;
        data[91] = -1.0;
        data[92] = 0.05;
        data[93] = 1024.0;
        data[94] = 1.221_730_5;
        data[95] = 857.0 / 482.0;
        data
    }

    /// The production command layer restores render-pass attachments to COMMON in
    /// `endRenderPass`; the probe clears without a pass, so do the same transition explicitly.
    fn restore_common(encoder: u64, texture: u64) {
        with_bridge(|bridge| {
            let Bridge {
                encoders, objects, ..
            } = bridge;
            let encoder = require_encoder_mut(encoders, objects, encoder)?;
            let texture = as_texture(objects.get(texture)?, texture)?;
            encoder
                .context
                .transition_texture(texture, ResourceUse::Common)
                .map_err(|source| BridgeError::Command {
                    kind: "probe restore common",
                    source,
                })
        })
        .expect("restore common");
    }

    /// Fill a render-target colour texture with a constant value and submit it, leaving COMMON.
    fn fill_color_texture(encoder: u64, texture: u64, rgba: [f32; 4]) {
        begin_command_list(encoder, None).expect("begin fill");
        clear_color_texture(encoder, texture, rgba).expect("clear colour");
        restore_common(encoder, texture);
        let value = submit(encoder).expect("submit fill");
        assert!(
            wait_for_fence(encoder, value, 5_000_000_000).expect("fill fence"),
            "fill submission completed"
        );
    }

    /// Copy `band` into every other 8-texel column of `source`: a vertical two-level band pattern
    /// that gives the CAS unsharp mask strong, non-monotonic high-frequency content.
    fn build_banded_source(encoder: u64, source: u64, band: u64) {
        const WIDTH: i32 = 857;
        const HEIGHT: i32 = 482;
        begin_command_list(encoder, None).expect("begin bands");
        let mut x = 8;
        while x < WIDTH {
            let width = (WIDTH - x).min(8);
            copy_texture_to_texture(encoder, band, source, 0, 0, x, 0, x, 0, width, HEIGHT)
                .expect("copy band");
            x += 16;
        }
        restore_common(encoder, source);
        restore_common(encoder, band);
        let value = submit(encoder).expect("submit bands");
        assert!(
            wait_for_fence(encoder, value, 5_000_000_000).expect("band fence"),
            "band submission completed"
        );
    }

    /// Blit `source` (857x482) into the 1280x720 back buffer, read row `row` back, present.
    ///
    /// The row is decoded to normalized RGBA: SDR 8-bit codes or HDR10 PQ codes. The readback
    /// happens **before** the present so it always sees the frame the blit just wrote
    /// (`last_blit_index` after present is the same buffer, but the ordering is explicit).
    fn blit_present_and_read_row(
        surface: u64,
        encoder: u64,
        source: u64,
        row: u32,
    ) -> (Vec<[f32; 4]>, bool) {
        acquire_surface(surface).expect("acquire");
        begin_command_list(encoder, None).expect("begin blit");
        blit_surface(encoder, surface, source).expect("blit");
        let value = submit(encoder).expect("submit blit");
        assert!(
            wait_for_fence(encoder, value, 5_000_000_000).expect("blit fence"),
            "blit submission completed"
        );
        let readback =
            with_bridge(|bridge| bridge.read_back_buffer_bytes(surface)).expect("readback");
        let hdr = readback.format == DXGI_FORMAT_R10G10B10A2_UNORM;
        let mut pixels = Vec::with_capacity(readback.width as usize);
        for x in 0..readback.width as usize {
            let offset = row as usize * readback.pitch as usize + x * 4;
            let texel = &readback.bytes[offset..offset + 4];
            pixels.push(if hdr {
                blit::pq::decode_r10g10b10a2([texel[0], texel[1], texel[2], texel[3]])
            } else {
                let rgba = decode_texel(texel, readback.format);
                [
                    rgba[0] as f32 / 255.0,
                    rgba[1] as f32 / 255.0,
                    rgba[2] as f32 / 255.0,
                    rgba[3] as f32 / 255.0,
                ]
            });
        }
        present_surface(surface).expect("present");
        (pixels, hdr)
    }

    fn row_luma(pixel: [f32; 4]) -> f32 {
        (pixel[0] + pixel[1] + pixel[2]) / 3.0
    }

    /// Sum of adjacent-pixel luma differences: the CAS A/B metric (contrast gain raises it).
    fn high_frequency_energy(row: &[[f32; 4]]) -> f64 {
        row.windows(2)
            .map(|pair| (row_luma(pair[1]) - row_luma(pair[0])).abs() as f64)
            .sum()
    }

    /// Device-removal + debug-layer validation gate shared by the HDR10/CAS GPU probes.
    fn assert_device_clean(tag: &str, label: &str) {
        let (removed, debug_layer) = with_bridge(|bridge| {
            Ok(bridge.session.as_ref().map_or((0, false), |session| {
                (
                    session.device.removed_reason(),
                    session.device.debug_layer_enabled(),
                )
            }))
        })
        .expect("device health");
        evidence(format!(
            "[{tag}] {label} device health: removed_reason=0x{removed:08X} \
             debug_layer={debug_layer}"
        ));
        assert_eq!(
            removed, 0,
            "DEVICE REMOVED during the {label} probe: 0x{removed:08X}"
        );
        if debug_layer {
            let log =
                std::fs::read_to_string(redstone_diag::validation_log_path()).unwrap_or_default();
            // The sink is append-only across probe runs; inspect only this session.
            let session = log.rsplit("[val-session] begin").next().unwrap_or_default();
            let errors = session
                .lines()
                .filter(|line| {
                    line.contains("[val] first sev=ERROR")
                        || line.contains("[val] first sev=CORRUPTION")
                        || line.contains("[val-count] sev=ERROR")
                        || line.contains("[val-count] sev=CORRUPTION")
                })
                .count();
            evidence(format!(
                "[{tag}] {label} validation: debug_layer=1 error_lines={errors} sink='{}'",
                redstone_diag::validation_log_path().display()
            ));
            assert_eq!(
                errors, 0,
                "the debug layer recorded an error during the {label} probe"
            );
        } else {
            evidence(format!(
                "[{tag}] {label} validation: debug_layer=0 (DX12_DEBUG_LAYER unset or \
                 unavailable); the DRED/device-removal check still ran"
            ));
        }
    }

    fn assert_probe_device_clean(label: &str) {
        assert_device_clean("dx12-blit", label);
    }

    /// Offscreen P69 compute probe: compile a CS, dispatch it, read the UAV back.
    ///
    /// The shader is the minimal shape of the LOD/shader-pack ABI (one `u0` structured UAV, no
    /// SRV/constants). It proves the four halves that were stubs until this wave:
    /// `D3DCompile cs_5_1` → `ComputePipeline::create` (root signature + PSO + shader-visible
    /// heap) → `dispatch_compute` (packed binding, tracked transitions, UAV barrier) → copy +
    /// map readback. The bad-HLSL create runs first and must return `0` without touching the
    /// device; `assert_device_clean` then gates DRED and every debug-layer ERROR/CORRUPTION.
    #[test]
    #[ignore = "GPU lease required: compute pipeline create/dispatch/UAV readback probe"]
    fn the_compute_dispatch_writes_a_uav_and_reads_it_back() {
        let _probe = ProbeSession::create();
        // The create-failure ABI path on a live session: 0, no panic, no device damage.
        assert_eq!(
            create_compute_pipeline(b"definitely not HLSL", 0, 1, 0)
                .expect("a compile failure is the ABI's zero-handle path"),
            0
        );

        const SHADER: &[u8] = b"RWStructuredBuffer<uint> OutValue : register(u0);\n\
            [numthreads(1, 1, 1)]\n\
            void main(uint3 id : SV_DispatchThreadID) { OutValue[id.x] = 0x00C0FFEEu + id.x; }\n";
        let pipeline = create_compute_pipeline(SHADER, 0, 1, 0).expect("compute pipeline");
        assert_ne!(pipeline, 0, "a valid cs_5_1 must return a real handle");

        const ELEMENTS: usize = 4;
        const BYTES: usize = ELEMENTS * 4;
        let uav = create_buffer(
            BufferUsage::from_raw(BufferUsage::UAV).raw() as i32,
            BYTES as i64,
        )
        .expect("UAV buffer");
        let readback = create_buffer(
            BufferUsage::from_raw(BufferUsage::MAP_READ | BufferUsage::COPY).raw() as i32,
            BYTES as i64,
        )
        .expect("readback buffer");
        let encoder = create_command_encoder().expect("encoder");

        begin_command_list(encoder, None).expect("begin compute list");
        let uav_binding = [ComputeDispatchBinding {
            buffer: uav,
            offset: 0,
            count: ELEMENTS as i32,
            stride: 4,
        }];
        // [ELEMENTS, 1, 1] groups: every thread writes its own element, so all four words are
        // deterministic (a UAV buffer has no defined initial contents).
        dispatch_compute(
            encoder,
            pipeline,
            &[],
            &[],
            &uav_binding,
            [ELEMENTS as i32, 1, 1],
        )
        .expect("dispatch");
        copy_buffer(encoder, uav, 0, readback, 0, BYTES as i64).expect("copy UAV to readback");
        // `dx12Submit` closes and executes the open list (the Java encoder submits while the
        // list is open). Calling `dx12EndCommandList` first would make `submit` the ABI's
        // empty-frame no-op, which reads back the untouched buffer.
        let value = submit(encoder).expect("submit compute");
        assert!(
            wait_for_fence(encoder, value, 5_000_000_000).expect("compute fence"),
            "the compute submission completed"
        );

        let (pointer, length) =
            map_buffer(readback, 0, BYTES as i64, true, false).expect("map the compute readback");
        assert_eq!(length, BYTES);
        // SAFETY: the mapping covers `length` bytes of a READBACK buffer the fence just covered;
        // the bytes are copied out before the unmap below.
        let words: Vec<u32> = unsafe {
            std::slice::from_raw_parts(pointer, length)
                .chunks_exact(4)
                .map(|word| u32::from_le_bytes([word[0], word[1], word[2], word[3]]))
                .collect()
        };
        unmap_buffer(readback);
        let expected: Vec<u32> = (0..ELEMENTS as u32)
            .map(|index| 0x00C0_FFEEu32.wrapping_add(index))
            .collect();
        assert_eq!(words, expected, "the UAV words the CS wrote");
        evidence(format!(
            "[dx12-compute] dispatch readback ok: {} words {:08X?}",
            words.len(),
            words
        ));

        destroy_compute_pipeline(pipeline);
        destroy_resource(uav);
        destroy_resource(readback);
        destroy_command_encoder(encoder);
        assert_device_clean("dx12-compute", "UAV dispatch");
    }

    /// Forced-HDR null-source clear/present: the oracle's black-clear branch and a plain present
    /// on an `R10G10B10A2` swapchain, with no acquisition of a world source in between.
    #[test]
    #[ignore = "GPU lease required: forced-HDR clear/present validation probe"]
    fn the_forced_hdr_null_source_clear_and_present_is_validation_clean() {
        let _probe = ProbeSession::create();
        set_hdr_config(2, 203);
        let hwnd = probe_window();
        let surface = create_surface(hwnd.0 as usize as u64).expect("surface");
        configure_surface(surface, 1280, 720, 0).expect("configure");
        let encoder = create_command_encoder().expect("encoder");
        for frame in 0..4 {
            acquire_surface(surface).expect("acquire");
            begin_command_list(encoder, None).expect("begin");
            blit_surface(encoder, surface, 0).expect("clear");
            let value = submit(encoder).expect("submit");
            assert!(
                wait_for_fence(encoder, value, 5_000_000_000).expect("fence"),
                "clear submission completed"
            );
            present_surface(surface).expect("present");
            evidence(format!(
                "[dx12-blit] forced-HDR clear/present frame {frame} complete"
            ));
        }
        assert_probe_device_clean("forced-HDR clear/present");
        destroy_surface(surface);
        destroy_command_encoder(encoder);
        destroy_probe_window(hwnd);
    }

    /// Offscreen async-submitter stress: the Java `submit()` handshake, driven directly against
    /// the bridge on a hidden-window swapchain, with no Minecraft client.
    ///
    /// Each frame is the production sequence: `acquire -> begin -> record a clear -> async begin /
    /// recording-ready / send-commands / wait-complete -> present gate`. The test also pins the
    /// typed failure and timeout paths:
    ///
    /// * an unknown encoder handle must fail the worker's submit (no Present, no hang);
    /// * a settle timeout while the worker waits for commands must unlatch (audit item 2.9);
    /// * destroy while a frame is in flight must join the worker promptly.
    ///
    /// With `DX12_DEBUG_LAYER=1` `assert_device_clean` fails on any ERROR/CORRUPTION line in this
    /// session's validation sink; the DRED device-removal check runs in both modes.
    #[test]
    #[ignore = "GPU lease required: async submitter offscreen begin/record/send/wait stress"]
    fn the_async_submitter_stress_offscreen_is_validation_clean() {
        use crate::async_render;

        let _probe = ProbeSession::create();
        let hwnd = probe_window();
        let surface = create_surface(hwnd.0 as usize as u64).expect("surface");
        configure_surface(surface, 320, 180, 0).expect("configure");
        let encoder = create_command_encoder().expect("encoder");
        async_render::init(1);
        assert!(async_render::is_running(), "the worker must be running");

        // Typed failure path: a handle the registry never created. The worker's submit returns a
        // typed `BridgeError` (unknown or stale handle), the settle still completes, and nothing
        // is presented.
        const UNKNOWN_CTX: u64 = 0xDEAD_0000_0000_0001;
        assert!(async_render::begin_frame(UNKNOWN_CTX));
        assert!(async_render::wait_recording_ready(5_000));
        assert!(async_render::send_commands_ready(UNKNOWN_CTX));
        assert!(async_render::wait_complete(10_000));
        async_render::quiesce_if_ctx(UNKNOWN_CTX);
        assert_eq!(
            async_render::stats().expect("stats").submit_failures,
            1,
            "an unknown encoder must be the worker's typed submit failure"
        );

        const FRAMES: u64 = 240;
        for frame in 0..FRAMES {
            acquire_surface(surface).expect("acquire");
            begin_command_list(encoder, None).expect("begin");
            // The oracle's null-source present path: a clear of the acquired back buffer.
            blit_surface(encoder, surface, 0).expect("clear");
            assert!(
                async_render::begin_frame(encoder),
                "frame {frame}: async begin"
            );
            assert!(
                async_render::wait_recording_ready(5_000),
                "frame {frame}: recording ready"
            );
            assert!(
                async_render::send_commands_ready(encoder),
                "frame {frame}: commands ready"
            );
            assert!(
                async_render::wait_complete(10_000),
                "frame {frame}: submit settle"
            );
            async_render::wait_for_present();
            if frame % 60 == 0 {
                // Drain the InfoQueue into the validation sink so a per-frame error is visible
                // even if the queue wraps before teardown.
                with_bridge(|bridge| {
                    if let Some(session) = bridge.session.as_ref() {
                        let _ = session.device.drain_info_queue();
                    }
                    Ok(())
                })
                .expect("drain info queue");
            }
        }
        async_render::quiesce_if_surface(surface);
        let stats = async_render::stats().expect("stats");
        assert_eq!(
            stats.submitted, FRAMES,
            "every frame reached Execute+Signal"
        );
        assert_eq!(stats.presented, FRAMES, "every frame reached Present");
        assert_eq!(
            stats.submit_failures, 1,
            "only the deliberate unknown-ctx frame"
        );
        assert_eq!(stats.present_failures, 0);
        assert_eq!(stats.fallback_previous, 0, "the worker kept up every frame");
        assert_eq!(stats.fallback_no_surface, 0);

        // Settle-timeout latch: begin a frame and never send commands. `wait_complete` must time
        // out, recover the latch, and leave the worker idle for teardown.
        assert!(async_render::begin_frame(encoder));
        assert!(async_render::wait_recording_ready(5_000));
        assert!(
            !async_render::wait_complete(20),
            "a frame with no commands must time out the settle"
        );
        async_render::quiesce_if_surface(surface);
        assert!(
            async_render::begin_frame(encoder),
            "a settle timeout must not wedge the async path"
        );
        assert!(async_render::wait_recording_ready(5_000));
        async_render::clear();
        async_render::quiesce_if_ctx(encoder);
        assert_eq!(async_render::stats().expect("stats").timeouts, 1);

        // Safe shutdown with a frame in flight: begin, never send, destroy. The worker must wake
        // from its commands wait and join promptly.
        assert!(async_render::begin_frame(encoder));
        assert!(async_render::wait_recording_ready(5_000));
        let started = std::time::Instant::now();
        async_render::destroy();
        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "destroy must wake a worker waiting for commands"
        );
        assert!(!async_render::is_running());

        assert_probe_device_clean("async submitter stress");
        let dred = with_bridge(|bridge| {
            Ok(bridge
                .session
                .as_ref()
                .and_then(|session| session.device.dred_summary()))
        })
        .expect("DRED summary");
        // `dred_summary()` is `Some` whenever the device exposes the interface; a clean run is
        // an empty breadcrumb chain with no page fault (only a device removal fills those).
        let removed = dred
            .as_ref()
            .is_some_and(|summary| !summary.breadcrumbs.is_empty() || summary.page_fault.is_some());
        assert!(
            !removed,
            "DRED recorded a device-removal breadcrumb: {}",
            dred.map_or_else(String::new, |summary| summary.to_line())
        );
        destroy_surface(surface);
        destroy_command_encoder(encoder);
        destroy_probe_window(hwnd);
    }

    /// Cross-encoder state: the frontend's world pass stays open on its own encoder while the
    /// shared capture/blit encoder records the depth capture and the FSR4 colour transition.
    ///
    /// This is the client's `renderLevel`-TAIL ordering (the capture hook runs before the vanilla
    /// pass ends), which produced debug-layer ERROR 527 in both directions: the capture's
    /// hard-coded `COMMON -> NON_PIXEL` barrier (actual `DEPTH_WRITE`) and then the world pass's
    /// own `DEPTH_WRITE/RENDER_TARGET -> COMMON` restore (already `COMMON` because the capture had
    /// restored it). The capture/dispatch now transition the game colour/depth through the
    /// **caller's** command-context tracker instead of raw barriers, so the `Before` is the real
    /// state for the shared encoder (same-encoder case) and `COMMON` for another encoder (whose
    /// list executes before the pass list).
    #[test]
    #[ignore = "GPU lease + FSR4 DLLs: cross-encoder world pass/capture/blit state ordering"]
    fn a_world_pass_open_across_the_shared_capture_and_blit_is_validation_clean() {
        let _probe = ProbeSession::create();
        assert!(fsr4_is_available(), "FSR4 context");
        set_hdr_config(2, 203);
        let hwnd = probe_window();
        let surface = create_surface(hwnd.0 as usize as u64).expect("surface");
        configure_surface(surface, 1280, 720, 0).expect("configure");
        let world = create_texture(4 | 8, 6, 857, 482, 1, 1).expect("world colour");
        // Ordinal 51 is the D32_FLOAT family (`formats::has_depth_aspect`); the client's world
        // depth is `dx12-tex#14 857x482 fmt=51`.
        let depth = create_texture(4 | 8, 51, 857, 482, 1, 1).expect("depth");
        // A second target for the "inner pass on top of the open world pass" case (the mod's own
        // LOD/RT/composite passes, and any pass that opens and closes while the world pass is still
        // open, must not hide the world pass's state from the capture).
        let inner = create_texture(4 | 8, 6, 320, 180, 1, 1).expect("inner colour");
        let pass_encoder = create_command_encoder().expect("pass encoder");
        let shared_encoder = create_command_encoder().expect("shared encoder");
        let inner_encoder = create_command_encoder().expect("inner encoder");
        // Three orderings over six frames:
        //  * same-encoder (the client's primary case: the capture/blit record into the list that
        //    already holds the world pass begin) — the attachments are `RENDER_TARGET`/
        //    `DEPTH_WRITE` at that point;
        //  * same-encoder **plus an inner pass on another target**, which is the case that defeated
        //    a "the pass I last saw" tracker: the inner pass's begin/end must not hide the world
        //    pass's attachments;
        //  * cross-encoder (the shared encoder's list executes before the pass list is submitted),
        //    where the real state is `COMMON`.
        for frame in 0..6 {
            acquire_surface(surface).expect("acquire");
            let mode = frame / 2;
            let shared = mode == 2;
            let reader = if shared { shared_encoder } else { pass_encoder };
            begin_command_list(pass_encoder, None).expect("begin pass list");
            begin_render_pass(
                pass_encoder,
                &[ColorPassRequest {
                    texture: world,
                    mip: 0,
                    clear: None,
                }],
                Some(DepthPassRequest {
                    texture: depth,
                    mip: 0,
                    clear: None,
                }),
                [0, 0, 857, 482],
            )
            .expect("pass begin");
            if mode == 1 {
                // Inner pass on a second encoder into an unrelated target, submitted before the
                // capture: the world pass is still open and its attachments are untouched.
                begin_command_list(inner_encoder, None).expect("begin inner list");
                begin_render_pass(
                    inner_encoder,
                    &[ColorPassRequest {
                        texture: inner,
                        mip: 0,
                        clear: None,
                    }],
                    None,
                    [0, 0, 320, 180],
                )
                .expect("inner pass begin");
                end_render_pass(inner_encoder).expect("inner pass end");
                let inner_value = submit(inner_encoder).expect("submit inner");
                assert!(
                    wait_for_fence(inner_encoder, inner_value, 5_000_000_000).expect("inner fence"),
                    "inner submission completed"
                );
            }
            begin_command_list(reader, None).expect("begin reader list");
            dlss_begin_frame(true, false);
            assert!(
                dlss_capture_frame(reader, surface, depth, &probe_camera_block()),
                "capture frame {frame}"
            );
            blit_surface(reader, surface, world).expect("blit");
            if shared {
                // Cross-encoder: submit the shared list first; the pass list is still unsubmitted.
                let shared_value = submit(shared_encoder).expect("submit shared");
                assert!(
                    wait_for_fence(shared_encoder, shared_value, 5_000_000_000)
                        .expect("shared fence"),
                    "shared submission completed"
                );
                end_render_pass(pass_encoder).expect("pass end");
            } else {
                // Same-encoder: end the pass, then submit the one list.
                end_render_pass(pass_encoder).expect("pass end");
            }
            let pass_value = submit(pass_encoder).expect("submit pass");
            assert!(
                wait_for_fence(pass_encoder, pass_value, 5_000_000_000).expect("pass fence"),
                "pass submission completed"
            );
            present_surface(surface).expect("present");
            evidence(format!(
                "[dx12-blit] cross-encoder pass/capture/blit frame {frame} complete"
            ));
        }
        assert_probe_device_clean("cross-encoder pass/capture/blit");
        destroy_resource(world);
        destroy_resource(depth);
        destroy_resource(inner);
        destroy_surface(surface);
        destroy_command_encoder(pass_encoder);
        destroy_command_encoder(shared_encoder);
        destroy_command_encoder(inner_encoder);
        destroy_probe_window(hwnd);
    }

    /// HDR10 present-callback HUD: the real `HudHdr` pipeline + PQ arming self-test + three counted
    /// composes on a 10-bit target, with the shadow ring sourced from an SDR premultiplied HUD.
    ///
    /// This is the `psoHdrHud` half of W5.8d: `FgHudState::new(..., pq=true)` binds the `b1` HDR
    /// block (paper white) as a root CBV, `arm` runs the PQ compose self-test against
    /// `R10G10B10A2`, and the counted compose path proves the callback's
    /// `copies == draws == presents` invariant. The FFX FI-swapchain/PQ colour-space half is the
    /// `framegen_hdr10_for_hwnd_swapchain_context_and_prepare` probe in `redstone-ffx`.
    #[test]
    #[ignore = "GPU lease + signed DLLs: HDR10 present-callback HUD arming/compose (PQ)"]
    fn the_hdr10_present_callback_hud_arms_and_composes_in_pq() {
        let _probe = ProbeSession::create();
        let encoder = create_command_encoder().expect("encoder");
        // SDR premultiplied-green HUD source (the Java GUI target format) and 10-bit compose targets.
        let hud = create_texture(4 | 8, 6, 64, 64, 1, 1).expect("hud");
        fill_color_texture(encoder, hud, [0.0, 0.5, 0.0, 0.5]);
        let world = create_texture(1 | 8, 48, 64, 64, 1, 1).expect("world");
        let output = create_texture(1 | 8, 48, 64, 64, 1, 1).expect("output");
        // Build the HudHdr pipeline for a 10-bit target and arm the state through the real paths.
        with_bridge(|bridge| {
            let Bridge {
                session, objects, ..
            } = bridge;
            let session = session.as_mut().ok_or(BridgeError::NotInitialized)?;
            let Session {
                device,
                blit,
                pipeline_cache,
                roots,
                fg_hud,
                ..
            } = session;
            let pipeline = blit
                .pipeline_for(
                    device,
                    pipeline_cache,
                    roots,
                    DXGI_FORMAT_R10G10B10A2_UNORM,
                    BlitVariant::HudHdr,
                )
                .map_err(|error| BridgeError::Argument {
                    message: format!("HudHdr pipeline: {error}"),
                })?;
            let state = crate::fg_hud::FgHudState::new(device, pipeline, true, 203.0)
                .map_err(|error| BridgeError::Argument { message: error })?;
            let hud_texture = as_texture(objects.get(hud)?, hud)?;
            let mut state = state;
            state
                .ensure_shadows(device, hud_texture)
                .map_err(|error| BridgeError::Argument { message: error })?;
            state
                .arm(device)
                .map_err(|error| BridgeError::Argument { message: error })?;
            assert!(state.stats().armed, "the PQ arming self-test must arm");
            assert!(
                state.stats().mismatch_ppm <= 100,
                "PQ self-test mismatch {} ppm exceeds 0.01%",
                state.stats().mismatch_ppm
            );
            *fg_hud = Some(state);
            Ok(())
        })
        .expect("arm the PQ HUD");
        // One real shadow copy from the SDR HUD, then three counted composes on 10-bit targets.
        begin_command_list(encoder, None).expect("begin");
        with_bridge(|bridge| {
            let Bridge {
                session,
                encoders,
                objects,
                ..
            } = bridge;
            let session = session.as_mut().ok_or(BridgeError::NotInitialized)?;
            let encoder = encoders
                .get_mut(encoder)
                .map_err(|error| BridgeError::Argument {
                    message: format!("probe encoder: {error:?}"),
                })?;
            let hud_texture = as_texture(objects.get(hud)?, hud)?;
            let state = session.fg_hud.as_mut().ok_or(BridgeError::NotInitialized)?;
            state
                .record_shadow_copy(&mut encoder.context, hud_texture)
                .map_err(|error| BridgeError::Argument { message: error })?;
            Ok(())
        })
        .expect("shadow copy");
        let value = submit(encoder).expect("submit shadow copy");
        assert!(
            wait_for_fence(encoder, value, 5_000_000_000).expect("fence"),
            "shadow copy completed"
        );
        let mut pixel = [0u8; 4];
        for index in 0..3 {
            begin_command_list(encoder, None).expect("begin compose");
            pixel = with_bridge(|bridge| {
                let Bridge {
                    session, objects, ..
                } = bridge;
                let session = session.as_mut().ok_or(BridgeError::NotInitialized)?;
                let Session { device, fg_hud, .. } = session;
                let state = fg_hud.as_mut().ok_or(BridgeError::NotInitialized)?;
                let world_texture = as_texture(objects.get(world)?, world)?;
                let output_texture = as_texture(objects.get(output)?, output)?;
                state
                    .compose_shadow_for_test(device, world_texture, output_texture, true)
                    .map_err(|error| BridgeError::Argument { message: error })
            })
            .unwrap_or_else(|error| panic!("compose {index}: {error}"));
        }
        let stats = with_bridge(|bridge| {
            Ok(bridge
                .session
                .as_ref()
                .and_then(|session| session.fg_hud.as_ref())
                .map(|state| state.stats()))
        })
        .expect("stats")
        .expect("HUD state");
        evidence(format!(
            "[dx12-fg] PQ HUD probe: mismatchPpm={} copies={} draws={} presents={} \
             shadowCopies={} armed={} pixelCode={:?}",
            stats.mismatch_ppm,
            stats.copies,
            stats.draws,
            stats.presents,
            stats.shadow_copies,
            u8::from(stats.armed),
            pixel
        ));
        assert_eq!(stats.copies, 3, "one copy per counted compose");
        assert_eq!(stats.draws, 3, "one HUD draw per counted compose");
        assert_eq!(stats.presents, 3, "one present counter per counted compose");
        // The counted pixel is the PQ-space blend pq(green)*0.5 + pq(blue)*0.5.
        let expected = {
            let green = crate::fg_hud::pq_display_codes([0.0, 1.0, 0.0], 203.0);
            let blue = crate::fg_hud::pq_display_codes([0.0, 0.0, 1.0], 203.0);
            [
                0.5 * green[0] + 0.5 * blue[0],
                0.5 * green[1] + 0.5 * blue[1],
                0.5 * green[2] + 0.5 * blue[2],
            ]
        };
        let word = u32::from_le_bytes(pixel);
        let codes = [
            f64::from(word & 0x3ff) / 1023.0,
            f64::from((word >> 10) & 0x3ff) / 1023.0,
            f64::from((word >> 20) & 0x3ff) / 1023.0,
        ];
        for (want, got) in expected.iter().zip(codes.iter()) {
            assert!(
                (got - want).abs() <= 6.0 / 1023.0,
                "PQ HUD compose code {got:.4} vs expected {want:.4}"
            );
        }
        assert!(
            ((f64::from((word >> 30) & 0x3) / 3.0) - 1.0).abs() <= 1.0 / 3.0,
            "PQ HUD alpha must be opaque"
        );
        assert_probe_device_clean("PQ HUD");
        destroy_resource(hud);
        destroy_resource(world);
        destroy_resource(output);
        destroy_command_encoder(encoder);
    }

    /// CAS A/B on the SDR present: `mode=1, sharpness=1` must raise the high-frequency energy of
    /// a synthetic band edge over the bilinear baseline, without moving flat band interiors.
    #[test]
    #[ignore = "GPU lease required: CAS sharpening A/B on a synthetic band edge"]
    fn cas_sharpening_increases_high_frequency_energy_on_the_sdr_present() {
        let _probe = ProbeSession::create();
        let hwnd = probe_window();
        let surface = create_surface(hwnd.0 as usize as u64).expect("surface");
        configure_surface(surface, 1280, 720, 0).expect("configure");
        with_bridge(|bridge| {
            assert!(
                !bridge.surfaces.get(surface).expect("surface").is_hdr(),
                "this probe needs the default SDR swapchain"
            );
            Ok(())
        })
        .expect("sdr surface");
        let encoder = create_command_encoder().expect("encoder");
        let source = create_texture(4 | 8, 6, 857, 482, 1, 1).expect("source");
        let band = create_texture(4 | 8, 6, 857, 482, 1, 1).expect("band source");
        fill_color_texture(encoder, source, [0.25, 0.25, 0.25, 1.0]);
        fill_color_texture(encoder, band, [0.75, 0.75, 0.75, 1.0]);
        build_banded_source(encoder, source, band);
        // A/B: bilinear (`pso`) vs CAS (`psoSharpen`) at sharpness 1.0, same source and frame.
        set_upscale_params(0, 0.0);
        let (baseline, hdr) = blit_present_and_read_row(surface, encoder, source, 360);
        assert!(!hdr, "the SDR probe must read an 8-bit back buffer");
        set_upscale_params(1, 1.0);
        let (sharpened, _) = blit_present_and_read_row(surface, encoder, source, 360);
        set_upscale_params(0, 0.0);
        let energy_off = high_frequency_energy(&baseline);
        let energy_on = high_frequency_energy(&sharpened);
        evidence(format!(
            "[dx12-blit] CAS A/B probe: edgeEnergy off={energy_off:.2} on={energy_on:.2} \
             ratio={:.3} row=360 width=1280",
            energy_on / energy_off.max(f64::MIN_POSITIVE)
        ));
        assert!(
            energy_off > 1.0,
            "the band pattern must produce edge energy: {energy_off}"
        );
        assert!(
            energy_on > energy_off * 1.02,
            "CAS did not raise high-frequency energy: off={energy_off:.2} on={energy_on:.2}"
        );
        // Flat interiors: the unsharp mask sees blur == c there, so both must stay at 0.25.
        let dark = row_luma(baseline[2]);
        let dark_cas = row_luma(sharpened[2]);
        assert!(
            (dark - 0.25).abs() < 0.02,
            "bilinear band interior {dark} is not 0.25"
        );
        assert!(
            (dark_cas - dark).abs() < 0.03,
            "CAS moved a flat band interior: {dark} -> {dark_cas}"
        );
        assert_probe_device_clean("CAS SDR A/B");
        destroy_resource(source);
        destroy_resource(band);
        destroy_surface(surface);
        destroy_command_encoder(encoder);
        destroy_probe_window(hwnd);
    }

    /// HDR10 present: force the `R10G10B10A2_UNORM` swapchain (`hdr=2`), blit five constant SDR
    /// sources and check the back-buffer PQ codes against the SMPTE ST 2084 reference, then run
    /// the CAS A/B on the HDR path (`psoHdrSharpen`) in PQ code space.
    #[test]
    #[ignore = "GPU lease required: forced HDR10 PQ curve + CAS on a synthetic band edge"]
    fn the_hdr10_present_writes_the_pq_curve_and_cas_energy() {
        let _probe = ProbeSession::create();
        // `hdr=2` forces the HDR10 swapchain even on an SDR panel (`DX12_HDR=2` does the same
        // through the environment override).
        set_hdr_config(2, 203);
        let hwnd = probe_window();
        let surface = create_surface(hwnd.0 as usize as u64).expect("surface");
        configure_surface(surface, 1280, 720, 0).expect("configure");
        with_bridge(|bridge| {
            let surface = bridge.surfaces.get(surface).expect("surface");
            assert!(
                surface.is_hdr(),
                "hdr=2 must force the HDR10 swapchain: {:?}",
                surface.hdr_config()
            );
            assert_eq!(
                surface.format().dxgi().0,
                24,
                "the forced swapchain must be R10G10B10A2_UNORM"
            );
            Ok(())
        })
        .expect("hdr surface");
        let encoder = create_command_encoder().expect("encoder");
        // The SDR->PQ curve at the default paper white (203 nits).
        let mut codes = Vec::new();
        for (index, value) in [0.0f32, 0.25, 0.5, 0.75, 1.0].into_iter().enumerate() {
            let source = create_texture(4 | 8, 6, 857, 482, 1, 1).expect("source");
            fill_color_texture(encoder, source, [value, value, value, 1.0]);
            let (row, hdr) = blit_present_and_read_row(surface, encoder, source, 360);
            assert!(hdr, "the HDR10 probe must read a 10-bit back buffer");
            assert_eq!(row.len(), 1280, "the back buffer must be display-width");
            let centre = row[640];
            for channel in centre {
                assert!(channel.is_finite(), "PQ code is not finite: {centre:?}");
                assert!(
                    (0.0..=1.0).contains(&channel),
                    "PQ code {channel} is outside 0..1"
                );
            }
            assert!(
                (centre[3] - 1.0).abs() < 2.0 / 3.0,
                "the world present must keep alpha opaque: {centre:?}"
            );
            // The clear quantizes to 8 bits first; the reference starts from that value.
            let quantized = (value * 255.0).round() / 255.0;
            let expected = blit::pq::sdr_to_pq(quantized, blit::pq::DEFAULT_PAPER_WHITE_NITS);
            assert!(
                (centre[0] - expected).abs() <= 4.0 / 1023.0,
                "HDR10 PQ code for SDR {value}: got {} expected {expected}",
                centre[0]
            );
            if index == 2 {
                // PQ is a distinct transfer: a 0.5 SDR grey must NOT read ~0.5.
                assert!(
                    (centre[0] - 0.5).abs() > 0.05,
                    "0.5 SDR grey was not PQ-encoded: {}",
                    centre[0]
                );
            }
            codes.push(centre[0]);
            destroy_resource(source);
        }
        assert!(
            codes.windows(2).all(|pair| pair[1] > pair[0]),
            "the PQ curve is not increasing: {codes:?}"
        );
        assert!(
            (codes[4] - 0.580_688_9).abs() < 4.0 / 1023.0,
            "SDR white must map to PQ(203 nits), not 1.0: {}",
            codes[4]
        );
        // CAS on the HDR path: the band edge must gain high-frequency energy in PQ codes while
        // the flat band interiors keep their exact PQ values.
        let source = create_texture(4 | 8, 6, 857, 482, 1, 1).expect("source");
        let band = create_texture(4 | 8, 6, 857, 482, 1, 1).expect("band");
        fill_color_texture(encoder, source, [0.25, 0.25, 0.25, 1.0]);
        fill_color_texture(encoder, band, [0.75, 0.75, 0.75, 1.0]);
        build_banded_source(encoder, source, band);
        set_upscale_params(0, 0.0);
        let (baseline, _) = blit_present_and_read_row(surface, encoder, source, 360);
        set_upscale_params(1, 1.0);
        let (sharpened, _) = blit_present_and_read_row(surface, encoder, source, 360);
        set_upscale_params(0, 0.0);
        let energy_off = high_frequency_energy(&baseline);
        let energy_on = high_frequency_energy(&sharpened);
        evidence(format!(
            "[dx12-blit] HDR10 CAS A/B probe: pqEnergy off={energy_off:.2} on={energy_on:.2} \
             ratio={:.3} paperWhite=203 codes={codes:?}",
            energy_on / energy_off.max(f64::MIN_POSITIVE)
        ));
        assert!(
            energy_off > 0.5,
            "the banded PQ row has no edge energy: {energy_off}"
        );
        assert!(
            energy_on > energy_off * 1.02,
            "CAS on the HDR path did not raise PQ edge energy: off={energy_off:.2} \
             on={energy_on:.2}"
        );
        let dark = row_luma(baseline[2]);
        let expected_dark = blit::pq::sdr_to_pq(64.0 / 255.0, 203.0);
        assert!(
            (dark - expected_dark).abs() < 0.01,
            "HDR10 band interior PQ code {dark} != {expected_dark}"
        );
        // HUD after upscale (`psoHdrHud`): a premultiplied green overlay must de-premultiply,
        // PQ-encode at the paper white and re-premultiply over the world. Expected for
        // straight SDR (0,1,0) at alpha 0.5: Rec.709->2020 (0.3293, 0.9195, 0.0880), x203 nits,
        // PQ, x0.5 = (0.2341, 0.2860, 0.1737).
        let hud = create_texture(1 | 4 | 8, 6, 1280, 720, 1, 1).expect("hud");
        fill_color_texture(encoder, hud, [0.0, 0.5, 0.0, 0.5]);
        set_hud_overlay(hud, 1280, 720);
        let black = create_texture(4 | 8, 6, 857, 482, 1, 1).expect("black source");
        fill_color_texture(encoder, black, [0.0, 0.0, 0.0, 1.0]);
        let (with_hud, _) = blit_present_and_read_row(surface, encoder, black, 360);
        set_hud_overlay(0, 0, 0);
        let (without_hud, _) = blit_present_and_read_row(surface, encoder, black, 360);
        let composed = with_hud[640];
        let expected_hud = [0.234_115, 0.285_970, 0.173_666];
        for (channel, expected) in composed[..3].iter().zip(expected_hud) {
            assert!(
                (*channel - expected).abs() <= 4.0 / 1023.0,
                "HDR10 HUD PQ composite {composed:?} != expected {expected_hud:?}"
            );
        }
        assert!(
            composed[1] > composed[0] && composed[1] > composed[2],
            "the green HUD must stay green-dominant: {composed:?}"
        );
        assert!(
            row_luma(without_hud[640]).abs() < 2.0 / 1023.0,
            "the world without a HUD must stay at PQ black: {:?}",
            without_hud[640]
        );
        evidence(format!(
            "[dx12-blit] HDR10 HUD composite probe: over black={composed:?} without HUD={:?}",
            without_hud[640]
        ));
        assert_probe_device_clean("HDR10 PQ+CAS");
        let status = hdr_status_text();
        evidence(format!("[dx12-blit] HDR10 probe status: {status}"));
        assert!(
            status.contains("hdr=1") && status.contains("fmt=24"),
            "the status line must expose the active HDR10 mode: {status}"
        );
        destroy_resource(source);
        destroy_resource(band);
        destroy_surface(surface);
        destroy_command_encoder(encoder);
        destroy_probe_window(hwnd);
    }

    /// FSR4 world output on the HDR10 swapchain: the provider's SDR output must reach the 10-bit
    /// back buffer through the PQ variant, measured against the **provider's own** SDR values
    /// (read back from the FSR4 output ring), not a hard-coded colour.
    #[test]
    #[ignore = "GPU lease + FSR4 DLLs: FSR4 output -> HDR10 PQ present"]
    fn the_fsr4_world_output_is_pq_encoded_on_the_hdr10_swapchain() {
        let _probe = ProbeSession::create();
        assert!(fsr4_is_available(), "FSR4 context");
        set_hdr_config(2, 203);
        let hwnd = probe_window();
        let surface = create_surface(hwnd.0 as usize as u64).expect("surface");
        configure_surface(surface, 1280, 720, 0).expect("configure");
        with_bridge(|bridge| {
            assert!(
                bridge.surfaces.get(surface).expect("surface").is_hdr(),
                "hdr=2 must force the HDR10 swapchain"
            );
            Ok(())
        })
        .expect("hdr surface");
        let color = create_texture(4 | 8, 6, 857, 482, 1, 1).expect("color");
        let depth = create_texture(4 | 8, 44, 857, 482, 1, 1).expect("depth");
        let encoder = create_command_encoder().expect("encoder");
        begin_command_list(encoder, None).expect("begin");
        clear_color_texture(encoder, color, [0.25, 0.50, 0.75, 1.0]).expect("clear color");
        clear_color_texture(encoder, depth, [0.5, 0.0, 0.0, 0.0]).expect("clear depth");
        restore_common(encoder, color);
        restore_common(encoder, depth);
        let value = submit(encoder).expect("submit clears");
        assert!(
            wait_for_fence(encoder, value, 5_000_000_000).expect("clear fence"),
            "clear submission completed"
        );
        dlss_begin_frame(true, false);
        assert!(
            dlss_capture_frame(encoder, surface, depth, &probe_camera_block()),
            "capture"
        );
        let capture_value = submit(encoder).expect("submit capture");
        assert!(
            wait_for_fence(encoder, capture_value, 5_000_000_000).expect("capture fence"),
            "capture submission completed"
        );
        acquire_surface(surface).expect("acquire");
        begin_command_list(encoder, None).expect("begin blit");
        // The ring slot this list records into is also the FSR4 output slot.
        let dispatch_slot = with_bridge(|bridge| {
            Ok(bridge
                .encoders
                .get(encoder)
                .expect("encoder")
                .context
                .current_slot())
        })
        .expect("dispatch slot");
        blit_surface(encoder, surface, color).expect("blit");
        with_bridge(|bridge| {
            assert_eq!(
                bridge.fsr4_path.blit_successes,
                1,
                "the FSR4 blit path did not dispatch ({}); the PQ assertion below would be \
                 meaningless",
                bridge
                    .fsr4_path
                    .last_skip
                    .as_deref()
                    .unwrap_or("no skip reason")
            );
            Ok(())
        })
        .expect("fsr4 dispatch latch");
        let value = submit(encoder).expect("submit blit");
        assert!(
            wait_for_fence(encoder, value, 5_000_000_000).expect("blit fence"),
            "blit submission completed"
        );
        let readback =
            with_bridge(|bridge| bridge.read_back_buffer_bytes(surface)).expect("readback");
        let centre_offset = 360 * readback.pitch as usize + 640 * 4;
        let centre = blit::pq::decode_r10g10b10a2(
            readback.bytes[centre_offset..centre_offset + 4]
                .try_into()
                .expect("4-byte texel"),
        );
        let back_buffer_sample = |x: usize| -> [f32; 4] {
            let at = 360 * readback.pitch as usize + x * 4;
            blit::pq::decode_r10g10b10a2(
                readback.bytes[at..at + 4].try_into().expect("4-byte texel"),
            )
        };
        evidence(format!(
            "[dx12-blit] HDR back buffer samples: x=638 {:?} x=640 {:?} x=642 {:?}",
            back_buffer_sample(638),
            back_buffer_sample(640),
            back_buffer_sample(642)
        ));
        // The provider's actual SDR output for this slot (read the ring texture directly).
        let fsr4_sdr = with_bridge(|bridge| -> Result<[u8; 3], BridgeError> {
            let session = bridge.session.as_ref().ok_or(BridgeError::NotInitialized)?;
            let output = session
                .fsr4_outputs
                .get(dispatch_slot)
                .ok_or_else(|| BridgeError::Argument {
                    message: "no FSR4 output for the dispatch slot".to_owned(),
                })?
                .raw()
                .clone();
            let pitch = aligned_pitch(1280, 4)?;
            let total = u64::from(pitch) * 720;
            let description = BufferDescription::for_buffer(4, total).map_err(|source| {
                BridgeError::Contract {
                    kind: "fsr4 output readback",
                    source,
                }
            })?;
            let mut staging = Buffer::create(&session.device, BufferUsage::READBACK, description)
                .map_err(|source| BridgeError::Resource {
                kind: "fsr4 output staging",
                source,
            })?;
            let fence = surface_raw::read_back_buffer(
                &session.device,
                &output,
                DXGI_FORMAT_R8G8B8A8_UNORM,
                1280,
                720,
                pitch,
                staging.raw(),
            )?;
            let _ = session.sync.update_queue_fence(fence);
            let range =
                staging
                    .map(MapAccess::Read, 0, total)
                    .map_err(|source| BridgeError::Resource {
                        kind: "fsr4 output map",
                        source,
                    })?;
            let offset = 360 * pitch as usize + 640 * 4;
            let bytes = range.as_slice();
            let sample = |x: usize, y: usize| -> [u8; 3] {
                let at = y * pitch as usize + x * 4;
                [bytes[at], bytes[at + 1], bytes[at + 2]]
            };
            evidence(format!(
                "[dx12-blit] FSR4 output ring samples: centre={:?} left={:?} right={:?} \
                 top={:?} bottom={:?} quarter={:?}",
                [bytes[offset], bytes[offset + 1], bytes[offset + 2]],
                sample(638, 360),
                sample(642, 360),
                sample(640, 358),
                sample(640, 362),
                sample(320, 180)
            ));
            Ok([bytes[offset], bytes[offset + 1], bytes[offset + 2]])
        })
        .expect("fsr4 output readback");
        // The colour is not grey, so the Rec.709->Rec.2020 matrix must be applied before PQ; a
        // per-channel `sdr_to_pq` would silently skip it (and mispredict this exact red).
        let linear = [
            blit::pq::srgb_to_linear(fsr4_sdr[0] as f32 / 255.0),
            blit::pq::srgb_to_linear(fsr4_sdr[1] as f32 / 255.0),
            blit::pq::srgb_to_linear(fsr4_sdr[2] as f32 / 255.0),
        ];
        let primaries = blit::pq::rec709_to_rec2020(linear);
        let expected = [
            blit::pq::linear_to_pq(primaries[0] * 203.0),
            blit::pq::linear_to_pq(primaries[1] * 203.0),
            blit::pq::linear_to_pq(primaries[2] * 203.0),
        ];
        evidence(format!(
            "[dx12-blit] FSR4 HDR10 sample: providerSDR={fsr4_sdr:?} backBufferPQ=[{:.5}, \
             {:.5}, {:.5}] expectedPQ=[{:.5}, {:.5}, {:.5}]",
            centre[0], centre[1], centre[2], expected[0], expected[1], expected[2]
        ));
        for (index, (got, want)) in centre[..3].iter().zip(expected).enumerate() {
            assert!(
                (got - want).abs() <= 4.0 / 1023.0,
                "FSR4->PQ channel {index}: back buffer {got} != PQ({}) = {want}",
                fsr4_sdr[index]
            );
            assert!(
                (got - fsr4_sdr[index] as f32 / 255.0).abs() > 0.02,
                "the FSR4 output was not PQ-encoded (channel {index} still looks linear SDR): \
                 {got}"
            );
        }
        assert_probe_device_clean("FSR4 HDR10");
        present_surface(surface).expect("present");
        destroy_surface(surface);
        destroy_command_encoder(encoder);
        destroy_probe_window(hwnd);
    }

    #[test]
    #[ignore = "GPU lease required: native blit path with capture + FSR4 + back-buffer readback"]
    fn the_native_blit_path_upscales_a_synthetic_frame() {
        let _probe = ProbeSession::create();
        assert!(fsr4_is_available(), "FSR4 context");
        let hwnd = probe_window();
        let surface = create_surface(hwnd.0 as usize as u64).expect("surface");
        configure_surface(surface, 1280, 720, 0).expect("configure");
        acquire_surface(surface).expect("acquire");
        let color = create_texture(4 | 8, 6, 857, 482, 1, 1).expect("color");
        let depth = create_texture(4 | 8, 44, 857, 482, 1, 1).expect("depth");
        let encoder = create_command_encoder().expect("encoder");
        begin_command_list(encoder, None).expect("begin");
        clear_color_texture(encoder, color, [0.25, 0.50, 0.75, 1.0]).expect("clear color");
        clear_color_texture(encoder, depth, [0.5, 0.0, 0.0, 0.0]).expect("clear depth");
        restore_common(encoder, color);
        restore_common(encoder, depth);
        // Close the list with the clears before the capture, like `renderLevel` TAIL after a W2
        // submit; `dlss_capture_frame` must reopen it (idempotent `begin` for the later blit).
        let clear_value = submit(encoder).expect("submit clears");
        assert!(
            wait_for_fence(encoder, clear_value, 5_000_000_000).expect("clear fence"),
            "clear submission completed"
        );
        assert!(
            !is_list_open(encoder).expect("list state"),
            "list is closed before capture"
        );
        dlss_begin_frame(true, false);
        assert!(
            dlss_capture_frame(encoder, surface, depth, &probe_camera_block()),
            "capture"
        );
        // Submit the capture first, then begin a new list for the blit. This rotates the
        // command-ring slot (0 -> 1), so the blit must find the frame's capture by frame id
        // instead of assuming its own current slot recorded it.
        let capture_value = submit(encoder).expect("submit capture");
        assert!(
            wait_for_fence(encoder, capture_value, 5_000_000_000).expect("capture fence"),
            "capture submission completed"
        );
        begin_command_list(encoder, None).expect("begin blit list");
        blit_surface(encoder, surface, color).expect("blit");
        let value = submit(encoder).expect("submit");
        assert!(
            wait_for_fence(encoder, value, 5_000_000_000).expect("fence"),
            "submission completed"
        );
        let pixels = readback_surface_pixels(surface).expect("readback");
        let center = &pixels[16..20];
        with_bridge(|bridge| {
            let session = bridge.session.as_ref().expect("session");
            assert_eq!(
                session.capture.capture_location(),
                Some((1, session.capture.frame_id())),
                "capture is stored in the reopened list's slot 1"
            );
            assert_eq!(bridge.fsr4_path.blit_successes, 1);
            assert!(
                bridge
                    .fsr4_path
                    .capture_fallback_logged
                    .as_deref()
                    .unwrap_or_default()
                    .contains("found the frame's capture"),
                "blit found the capture across slots: {:?}",
                bridge.fsr4_path.capture_fallback_logged
            );
            Ok(())
        })
        .expect("capture lookup assertions");
        evidence(format!(
            "[dx12-fsr] native blit probe center={center:?} (3x3 RGBA)"
        ));
        assert!(
            center[0] + center[1] + center[2] > 6,
            "FSR4 native blit left the centre black: {center:?}"
        );
        present_surface(surface).expect("present");
        destroy_surface(surface);
        destroy_command_encoder(encoder);
        destroy_probe_window(hwnd);
    }

    /// Presented-frame capture (`dx12DumpSurfaceToPpm`): a synthetic surface whose top row and
    /// bottom row carry distinct colours must round-trip through the real one-shot copy, fence
    /// wait, map and PPM writer with **row 0 = top**, at the swapchain resolution, and no vertical
    /// flip. The same presented buffer then feeds `dx12ReadbackSurfacePixels`, so the packed-int
    /// sample and the dump must agree (top-left red, bottom-left blue).
    ///
    /// This is the orientation contract the C++/Rust parity run depends on: the vanilla
    /// `Screenshot` fallback is flipped and at the render resolution, so a flipped/swapped dump
    /// would keep the capture comparison invalid even when every pixel is otherwise correct.
    #[test]
    #[ignore = "GPU lease required: presented-frame PPM dump round-trip on a synthetic surface"]
    fn the_present_dump_round_trips_a_known_top_and_bottom_row() {
        const WIDTH: u32 = 1280;
        const HEIGHT: u32 = 720;
        const TOP: [f32; 4] = [1.0, 0.0, 0.0, 1.0];
        const BOTTOM: [f32; 4] = [0.0, 0.0, 1.0, 1.0];
        let _probe = ProbeSession::create();
        // The PPM channel order is the SDR contract; force it even on an HDR-capable display.
        set_hdr_config(0, 203);
        // Neutralise the present-path variants so `blit_surface` takes the exact-size copy
        // (`CopyTextureRegion`), which is the only path that cannot resample the pattern rows.
        set_upscale_params(0, 0.0);
        fsr4_set_config(false, 0);
        set_hud_overlay(0, 0, 0);
        let hwnd = probe_window();
        let surface = create_surface(hwnd.0 as usize as u64).expect("surface");
        configure_surface(surface, WIDTH as i32, HEIGHT as i32, 0).expect("configure");
        with_bridge(|bridge| {
            assert!(
                !bridge.surfaces.get(surface)?.is_hdr(),
                "hdr=0 must give the SDR swapchain for the PPM channel-order contract"
            );
            Ok(())
        })
        .expect("SDR surface");

        let encoder = create_command_encoder().expect("encoder");
        let source = create_texture(4 | 8, 6, WIDTH as i32, HEIGHT as i32, 1, 1).expect("source");
        begin_command_list(encoder, None).expect("begin pattern");
        clear_color_texture(encoder, source, [0.0, 0.0, 0.0, 1.0]).expect("clear black");
        clear_color_texture_region(encoder, source, TOP, [0, 0, WIDTH as i32, 1])
            .expect("top row red");
        clear_color_texture_region(
            encoder,
            source,
            BOTTOM,
            [0, HEIGHT as i32 - 1, WIDTH as i32, 1],
        )
        .expect("bottom row blue");
        restore_common(encoder, source);
        let value = submit(encoder).expect("submit pattern");
        assert!(
            wait_for_fence(encoder, value, 5_000_000_000).expect("pattern fence"),
            "pattern submission completed"
        );

        acquire_surface(surface).expect("acquire");
        begin_command_list(encoder, None).expect("begin copy");
        blit_surface(encoder, surface, source).expect("blit");
        let value = submit(encoder).expect("submit copy");
        assert!(
            wait_for_fence(encoder, value, 5_000_000_000).expect("copy fence"),
            "copy submission completed"
        );
        present_surface(surface).expect("present");

        let path =
            std::env::temp_dir().join(format!("dx12-present-dump-{}.ppm", std::process::id()));
        let path_text = path.to_str().expect("utf-8 temp path").to_owned();
        let report = match dump_surface_to_ppm(surface, &path_text) {
            Ok(report) => report,
            Err(error) => panic!("present dump failed: {error}"),
        };
        assert_eq!(
            (report.width, report.height),
            (WIDTH, HEIGHT),
            "the dump must be the swapchain/window size, not the render resolution"
        );
        assert!(!report.hdr_decoded, "an SDR swapchain has no PQ decode");
        assert_eq!(report.format, 28, "R8G8B8A8_UNORM");
        let ppm = std::fs::read(&path).expect("read the written PPM");
        let _ = std::fs::remove_file(&path);
        let header = format!("P6\n{WIDTH} {HEIGHT}\n255\n");
        assert!(
            ppm.starts_with(header.as_bytes()),
            "P6 header must carry the swapchain size: {:?}",
            String::from_utf8_lossy(&ppm[..header.len()])
        );
        let body = &ppm[header.len()..];
        assert_eq!(
            body.len(),
            (WIDTH * HEIGHT * 3) as usize,
            "24-bit P6 rows, no padding in the file"
        );
        let row = |y: u32| -> &[u8] {
            let stride = (WIDTH * 3) as usize;
            &body[y as usize * stride..(y as usize + 1) * stride]
        };
        // Row 0 is the source's TOP row; the last row is the source's BOTTOM row. A vertical
        // flip swaps these two assertions, which is exactly the regression this probe catches.
        assert_eq!(&row(0)[..3], [255, 0, 0], "row 0 must be the top red row");
        assert_eq!(
            &row(0)[(WIDTH as usize - 1) * 3..],
            [255, 0, 0],
            "the red row must be uniform across the top"
        );
        assert_eq!(
            &row(HEIGHT - 1)[..3],
            [0, 0, 255],
            "the last row must be the bottom blue row"
        );
        assert_eq!(
            &row(HEIGHT - 1)[(WIDTH as usize - 1) * 3..],
            [0, 0, 255],
            "the blue row must be uniform across the bottom"
        );
        assert_eq!(
            &row(HEIGHT / 2)[..3],
            [0, 0, 0],
            "the middle row is the black clear: the bands did not bleed"
        );

        // The 3x3 packed-int readback of the same presented buffer: row-major RGBA samples at
        // (0,0), (w/2,0), (w-1,0) / (0,h/2) ... / (0,h-1) ...; TL red and BL blue.
        let pixels = readback_surface_pixels(surface).expect("readback");
        assert_eq!(pixels.len(), 36, "3x3 RGBA is int[36]");
        assert_eq!(
            [pixels[0], pixels[1], pixels[2], pixels[3]],
            [255, 0, 0, 255],
            "TL sample must be the top-left red texel"
        );
        assert_eq!(
            [pixels[24], pixels[25], pixels[26], pixels[27]],
            [0, 0, 255, 255],
            "BL sample must be the bottom-left blue texel"
        );
        assert_probe_device_clean("present dump");
        destroy_resource(source);
        destroy_surface(surface);
        destroy_command_encoder(encoder);
        destroy_probe_window(hwnd);
    }

    /// HDR10 capture: a forced `R10G10B10A2_UNORM` swapchain stores PQ codes, so the dump must
    /// decode them back to the SDR value the source held (the oracle's `hdrDecodeTexelToSdr8`) and
    /// report `hdrDecoded=1`; an identity/scaled read would land near 0.43*255 instead of 128.
    #[test]
    #[ignore = "GPU lease required: HDR10 presented-frame PPM PQ decode on a synthetic surface"]
    fn the_present_dump_decodes_hdr10_pq_codes_back_to_sdr() {
        const WIDTH: u32 = 1280;
        const HEIGHT: u32 = 720;
        let _probe = ProbeSession::create();
        set_hdr_config(2, 203);
        set_upscale_params(0, 0.0);
        fsr4_set_config(false, 0);
        set_hud_overlay(0, 0, 0);
        let hwnd = probe_window();
        let surface = create_surface(hwnd.0 as usize as u64).expect("surface");
        configure_surface(surface, WIDTH as i32, HEIGHT as i32, 0).expect("configure");
        with_bridge(|bridge| {
            let surface = bridge.surfaces.get(surface)?;
            assert!(surface.is_hdr(), "hdr=2 must force the HDR10 swapchain");
            assert_eq!(surface.format().dxgi().0, 24, "R10G10B10A2_UNORM");
            Ok(())
        })
        .expect("HDR10 surface");
        let encoder = create_command_encoder().expect("encoder");
        let source = create_texture(4 | 8, 6, WIDTH as i32, HEIGHT as i32, 1, 1).expect("source");
        fill_color_texture(encoder, source, [0.5, 0.5, 0.5, 1.0]);
        // The HDR present path always draws (PQ encode), so the row is read as PQ codes.
        let (row, hdr) = blit_present_and_read_row(surface, encoder, source, HEIGHT / 2);
        assert!(hdr, "the HDR10 probe must read a 10-bit back buffer");
        let pq = row[WIDTH as usize / 2];
        assert!(
            (pq[0] - 0.5).abs() > 0.05,
            "the back buffer must hold PQ codes, got {pq:?}"
        );
        let path =
            std::env::temp_dir().join(format!("dx12-present-dump-hdr-{}.ppm", std::process::id()));
        let path_text = path.to_str().expect("utf-8 temp path").to_owned();
        let report = match dump_surface_to_ppm(surface, &path_text) {
            Ok(report) => report,
            Err(error) => panic!("HDR10 present dump failed: {error}"),
        };
        assert_eq!((report.width, report.height), (WIDTH, HEIGHT));
        assert!(report.hdr_decoded, "R10G10B10A2 must be PQ-decoded");
        assert_eq!(report.format, 24, "R10G10B10A2_UNORM");
        assert_eq!(report.paper_white_nits, 203);
        let ppm = std::fs::read(&path).expect("read the HDR10 PPM");
        let _ = std::fs::remove_file(&path);
        let header = format!("P6\n{WIDTH} {HEIGHT}\n255\n");
        assert!(ppm.starts_with(header.as_bytes()), "P6 header");
        let body = &ppm[header.len()..];
        let at = ((HEIGHT / 2) * WIDTH + WIDTH / 2) as usize * 3;
        let centre = [body[at], body[at + 1], body[at + 2]];
        // PQ-round-trip of the 8-bit source grey: 10-bit code quantization allows +-2 codes.
        for channel in centre {
            assert!(
                channel.abs_diff(128) <= 2,
                "HDR10 PQ->SDR round trip must give ~128, got {centre:?}"
            );
        }
        assert_probe_device_clean("HDR10 present dump");
        destroy_resource(source);
        destroy_surface(surface);
        destroy_command_encoder(encoder);
        destroy_probe_window(hwnd);
    }

    /// The W5.3b live gate: the surface adopts the FFX-created ForHwnd FI swapchain, every frame
    /// runs capture → FSR4 → `PrepareV2` → the frame-generation callback → `Present`, and the
    /// counters report `presented = rendered + generated`.
    #[test]
    #[ignore = "GPU lease required: live AMD FG swapchain adoption + PrepareV2 + interpolation"]
    fn the_native_framegen_live_path_prepares_and_interpolates() {
        const FRAMES: u64 = 8;
        let _probe = ProbeSession::create();
        amd_fg_set_config(true);
        assert!(fsr4_is_available(), "FSR4 context");
        let hwnd = probe_window();
        let surface = create_surface(hwnd.0 as usize as u64).expect("surface");
        configure_surface(surface, 1280, 720, 0).expect("configure");
        // Configure must have created + adopted the FFX FI swapchain. Failure to attach is a
        // fallback (by design), so the live gate asserts the attach actually happened.
        with_bridge(|bridge| {
            assert!(
                bridge.framegen.is_active(),
                "live FG not active after configure: {}",
                bridge.framegen.status_text()
            );
            assert_eq!(bridge.fg_surface, Some(surface));
            let surface_state = bridge.surfaces.get(surface).expect("surface");
            assert!(
                surface_state.is_external_swapchain(),
                "surface did not adopt the FFX FI swapchain"
            );
            assert_eq!(surface_state.buffer_count(), 4);
            Ok(())
        })
        .expect("live FG attach assertions");
        evidence(format!(
            "[dx12-fg] native live probe begin: surface=0x{surface:016X} frames={FRAMES} \
             status='{}'",
            amd_fg_status()
        ));

        // Synthetic GUI target: display-sized RGBA8, uniformly 50 % premultiplied green. The
        // callback must composite it after interpolation, so the composed pixel is deterministic
        // (the probe's direct compose check below asserts it).
        let hud = create_texture(1 | 4 | 8, 6, 1280, 720, 1, 1).expect("hud texture");
        let color = create_texture(4 | 8, 6, 857, 482, 1, 1).expect("color");
        let depth = create_texture(4 | 8, 44, 857, 482, 1, 1).expect("depth");
        let encoder = create_command_encoder().expect("encoder");
        begin_command_list(encoder, None).expect("begin hud fill");
        clear_color_texture(encoder, hud, [0.0, 0.5, 0.0, 0.5]).expect("clear hud");
        restore_common(encoder, hud);
        let value = submit(encoder).expect("submit hud fill");
        assert!(
            wait_for_fence(encoder, value, 5_000_000_000).expect("hud fill fence"),
            "HUD fill submission completed"
        );
        set_hud_overlay(hud, 1280, 720);
        for frame in 0..FRAMES {
            acquire_surface(surface).expect("acquire");
            // Render pass stand-in: fill a render-resolution colour and depth target, then submit
            // (the game's renderLevel TAIL precedes the capture, which reopens the list).
            begin_command_list(encoder, None).expect("begin");
            // Match the texture's optimized clear value (black) so the validation layer records no
            // WARNING 820; the FSR/FG path does not depend on the synthetic colour content.
            clear_color_texture(encoder, color, [0.0, 0.0, 0.0, 1.0]).expect("clear color");
            clear_color_texture(encoder, depth, [0.5, 0.0, 0.0, 0.0]).expect("clear depth");
            restore_common(encoder, color);
            restore_common(encoder, depth);
            let value = submit(encoder).expect("submit clears");
            assert!(
                wait_for_fence(encoder, value, 5_000_000_000).expect("clear fence"),
                "clear submission completed"
            );
            dlss_begin_frame(true, false);
            assert!(
                dlss_capture_frame(encoder, surface, depth, &probe_camera_block()),
                "frame {frame}: capture"
            );
            let value = submit(encoder).expect("submit capture");
            assert!(
                wait_for_fence(encoder, value, 5_000_000_000).expect("capture fence"),
                "capture submission completed"
            );
            // The blit path runs FSR4 and then the FG prepare on the same open list; Java submits
            // it and presents through the adopted FI swapchain.
            begin_command_list(encoder, None).expect("begin blit");
            blit_surface(encoder, surface, color).expect("blit");
            let value = submit(encoder).expect("submit blit");
            assert!(
                wait_for_fence(encoder, value, 5_000_000_000).expect("blit fence"),
                "blit submission completed"
            );
            present_surface(surface).expect("present");
        }

        // The FI swapchain presents (and runs its present callback) on its own thread; drain the
        // pending presents so the counter snapshot below is quiescent instead of one frame short.
        let _ =
            with_bridge(|bridge| Ok(bridge.framegen.drain_presents())).expect("drain FG presents");
        std::thread::sleep(Duration::from_millis(100));

        // HUD callback gate on the first FG attach epoch (the soak has no resize, so this is the
        // shipped steady-state contract): every presented frame is copied and HUD-composited, one
        // shadow copy per rendered frame, no failures, 0.00 % self-test mismatch.
        let (rendered_before, generated_before, presented_before, hud_before) =
            with_bridge(|bridge| {
                let (rendered, generated, presented) = bridge.framegen.frames();
                let hud = bridge
                    .session
                    .as_ref()
                    .and_then(|session| session.fg_hud.as_ref())
                    .expect("FG HUD state during the frame loop")
                    .stats();
                Ok((rendered, generated, presented, hud))
            })
            .expect("pre-resize HUD stats");
        evidence(format!(
            "[dx12-fg] native live probe HUD epoch-1: rendered={rendered_before} \
             generated={generated_before} presented={presented_before} hudCbPresents={} \
             hudCbCopies={} hudCbDraws={} hudFailures={} hudShadowCopies={} hudMismatch={:.2}%",
            hud_before.presents,
            hud_before.copies,
            hud_before.draws,
            hud_before.failures,
            hud_before.shadow_copies,
            hud_before.mismatch_ppm as f64 / 10_000.0
        ));
        assert!(
            hud_before.armed && !hud_before.failed,
            "present-callback HUD route did not arm"
        );
        assert_eq!(
            hud_before.presents, presented_before,
            "one present callback per presented frame (rendered + generated)"
        );
        assert_eq!(
            hud_before.copies, hud_before.presents,
            "every present callback copies the current frame"
        );
        assert_eq!(
            hud_before.draws, hud_before.presents,
            "every present callback draws the HUD"
        );
        assert_eq!(hud_before.failures, 0, "no present-callback failures");
        assert!(
            hud_before.shadow_copies >= FRAMES,
            "one HUD shadow copy per rendered frame"
        );
        assert!(
            hud_before.mismatch_ppm <= 100,
            "self-test HUD mismatch {} ppm exceeds 0.01%",
            hud_before.mismatch_ppm
        );
        assert_eq!(rendered_before, FRAMES);
        assert_eq!(presented_before, rendered_before + generated_before);

        // Live resize: the surface must detach the FI swapchain (device idle), destroy the FG pair,
        // rebuild its own swapchain, resize it, and attach a fresh FI pair at the new size.
        configure_surface(surface, 1024, 576, 0).expect("resize with live FG");
        with_bridge(|bridge| {
            assert_eq!(
                bridge.fg_surface,
                Some(surface),
                "resize must re-attach the FI swapchain"
            );
            let surface_state = bridge.surfaces.get(surface).expect("surface");
            assert!(surface_state.is_external_swapchain());
            assert_eq!((surface_state.width(), surface_state.height()), (1024, 576));
            assert_eq!(surface_state.buffer_count(), 4);
            assert!(bridge.framegen.is_active());
            Ok(())
        })
        .expect("live FG resize assertions");
        acquire_surface(surface).expect("acquire after resize");
        begin_command_list(encoder, None).expect("begin resize frame");
        clear_color_texture(encoder, color, [0.0, 0.0, 0.0, 1.0]).expect("clear color");
        clear_color_texture(encoder, depth, [0.5, 0.0, 0.0, 0.0]).expect("clear depth");
        restore_common(encoder, color);
        restore_common(encoder, depth);
        let value = submit(encoder).expect("submit resize clears");
        assert!(
            wait_for_fence(encoder, value, 5_000_000_000).expect("resize clear fence"),
            "resize clear submission completed"
        );
        dlss_begin_frame(true, false);
        assert!(
            dlss_capture_frame(encoder, surface, depth, &probe_camera_block()),
            "resize capture"
        );
        let value = submit(encoder).expect("submit resize capture");
        assert!(
            wait_for_fence(encoder, value, 5_000_000_000).expect("resize capture fence"),
            "resize capture submission completed"
        );
        begin_command_list(encoder, None).expect("begin resize blit");
        blit_surface(encoder, surface, color).expect("resize blit");
        let value = submit(encoder).expect("submit resize blit");
        assert!(
            wait_for_fence(encoder, value, 5_000_000_000).expect("resize blit fence"),
            "resize blit submission completed"
        );
        present_surface(surface).expect("resize present");
        const TOTAL_FRAMES: u64 = FRAMES + 1;

        // Direct assertion of the callback's composited pixels: run the real callback compose
        // (last HUD shadow copy + copy of the world) into a scratch pair and read it back. The HUD
        // is uniform premultiplied green, so the expected result is deterministic:
        // (0, 0.5*255, 0.5*255, 255) = (0, 128, 128, 255).
        let world = create_texture(1 | 4 | 8, 6, 16, 16, 1, 1).expect("compose world");
        let host_output = create_texture(1 | 8, 6, 16, 16, 1, 1).expect("compose output");
        let pixel = with_bridge(|bridge| {
            let Bridge {
                session, objects, ..
            } = bridge;
            let session = session.as_mut().ok_or(BridgeError::NotInitialized)?;
            let Session { device, fg_hud, .. } = session;
            let state = fg_hud.as_mut().ok_or_else(|| BridgeError::Argument {
                message: "probe: no FG HUD state".to_owned(),
            })?;
            let world_texture = match objects.get(world)? {
                Object::Texture(texture) => texture,
                _ => {
                    return Err(BridgeError::Argument {
                        message: "probe: world handle is not a texture".to_owned(),
                    });
                }
            };
            let output_texture = match objects.get(host_output)? {
                Object::Texture(texture) => texture,
                _ => {
                    return Err(BridgeError::Argument {
                        message: "probe: output handle is not a texture".to_owned(),
                    });
                }
            };
            state
                .compose_shadow_for_test(device, world_texture, output_texture, false)
                .map_err(|reason| BridgeError::Argument {
                    message: format!("probe compose: {reason}"),
                })
        })
        .expect("HUD compose pixel");
        evidence(format!(
            "[dx12-fg] native live probe HUD compose pixel: rgba={pixel:?} (expected ~[0,128,128,255])"
        ));
        assert!(
            (pixel[0] as i32).abs() <= 3
                && (pixel[1] as i32 - 128).abs() <= 3
                && (pixel[2] as i32 - 128).abs() <= 3
                && (pixel[3] as i32 - 255).abs() <= 3,
            "present callback HUD pixels are wrong: {pixel:?}"
        );

        with_bridge(|bridge| {
            let (rendered, generated, presented) = bridge.framegen.frames();
            let (prepare_ok, prepare_fail) = bridge.framegen.prepare_counts();
            let hud = bridge
                .session
                .as_ref()
                .and_then(|session| session.fg_hud.as_ref())
                .expect("FG HUD state after the live probe")
                .stats();
            evidence(format!(
                "[dx12-fg] native live probe stats: rendered={rendered} generated={generated} \
                 presented={presented} appPresents={} prepareOk={prepare_ok} prepareFail={prepare_fail} \
                 hudRoute={} hudCbPresents={} hudCbCopies={} hudCbDraws={} hudFailures={} \
                 hudShadowCopies={} hudMismatch={:.2}% status='{}'",
                bridge.framegen.app_presents(),
                if hud.armed && !hud.failed { "callback" } else { "blit" },
                hud.presents,
                hud.copies,
                hud.draws,
                hud.failures,
                hud.shadow_copies,
                hud.mismatch_ppm as f64 / 10_000.0,
                bridge.framegen.status_text()
            ));
            assert_eq!(
                rendered, TOTAL_FRAMES,
                "every blit configured one FG frame"
            );
            assert_eq!(
                prepare_ok, TOTAL_FRAMES,
                "one PrepareV2 per rendered frame"
            );
            assert_eq!(prepare_fail, 0);
            assert!(
                generated > 0,
                "the frame-generation callback produced no interpolated frame"
            );
            assert_eq!(
                presented,
                rendered + generated,
                "presented must be rendered + generated"
            );
            assert_eq!(bridge.framegen.app_presents(), TOTAL_FRAMES);
            assert!(bridge.framegen.is_active());
            assert!(
                hud.armed && !hud.failed,
                "the present-callback HUD route did not arm"
            );
            // The resize destroyed and recreated the FG pair, so the HUD counters are per attach
            // epoch: the epoch-1 totals were asserted before the resize. Here the new epoch must
            // still show a consistent copy/draw/present triple.
            assert!(hud.presents >= 1, "the new FG epoch presented no frame");
            assert_eq!(hud.copies, hud.presents, "every callback copied the frame");
            assert_eq!(hud.draws, hud.presents, "every callback drew the HUD");
            assert_eq!(hud.failures, 0, "no present-callback failures");
            assert!(
                hud.shadow_copies >= 1,
                "one HUD shadow copy per rendered frame"
            );
            assert!(
                hud.mismatch_ppm <= 100,
                "self-test HUD mismatch {} ppm exceeds 0.01%",
                hud.mismatch_ppm
            );
            Ok(())
        })
        .expect("live FG counters");

        let removed = with_bridge(|bridge| {
            Ok(bridge
                .session
                .as_ref()
                .map_or(0, |session| session.device.removed_reason()))
        })
        .expect("device health");
        evidence(format!(
            "[dx12-fg] native live probe device health: removed_reason=0x{removed:08X}"
        ));
        assert_eq!(removed, 0, "DEVICE REMOVED during the live FG probe");

        destroy_surface(surface);
        assert!(!amd_fg_is_active(), "destroy must clear the live latch");
        destroy_command_encoder(encoder);
        destroy_probe_window(hwnd);
        amd_fg_set_config(false);
    }

    /// The clean-fallback half of the live attach: the surface releases its own swapchain before
    /// the FFX ForHwnd create, and on failure `restore_created_swapchain` rebuilds it. This probe
    /// drives exactly those two surface calls (no FG provider needed) and then presents through
    /// the restored surface-owned swapchain.
    #[test]
    #[ignore = "GPU lease required: release/restore of the surface-owned swapchain"]
    fn the_surface_restores_its_own_swapchain_after_a_released_fi_attach() {
        let _probe = ProbeSession::create();
        let hwnd = probe_window();
        let surface = create_surface(hwnd.0 as usize as u64).expect("surface");
        configure_surface(surface, 1280, 720, 0).expect("configure");
        // No amd_fg push: the surface owns a normal swapchain and the fallback path is the normal
        // present path.
        with_bridge(|bridge| {
            assert!(
                !bridge
                    .surfaces
                    .get(surface)
                    .expect("surface")
                    .is_external_swapchain()
            );
            Ok(())
        })
        .expect("normal swapchain");

        // 1. Release the surface-owned swapchain, as `framegen_attach` does before the FFX create.
        with_bridge(|bridge| {
            let session = bridge.session.as_ref().ok_or(BridgeError::NotInitialized)?;
            let surface_state = bridge.surfaces.get_mut(surface)?;
            surface_state
                .release_swapchain_for_external(&session.device, Some(DEFAULT_WAIT_TIMEOUT))
                .map_err(|source| BridgeError::Surface {
                    kind: "probe release swapchain",
                    source,
                })?;
            assert!(
                surface_state.swap_chain().is_none(),
                "release must drop the swapchain"
            );
            Ok(())
        })
        .expect("release");

        // 2. The failed attach's cleanup restores the surface-owned swapchain (exactly the path
        //    `restore_after_failed_attach` takes).
        with_bridge(|bridge| {
            let session = bridge.session.as_ref().ok_or(BridgeError::NotInitialized)?;
            let surface_state = bridge.surfaces.get_mut(surface)?;
            surface_state
                .restore_created_swapchain(&session.device, Some(DEFAULT_WAIT_TIMEOUT))
                .map_err(|source| BridgeError::Surface {
                    kind: "probe restore swapchain",
                    source,
                })?;
            assert!(!surface_state.is_external_swapchain());
            assert_eq!(surface_state.buffer_count(), 4);
            Ok(())
        })
        .expect("restore");

        // 3. The normal acquire/blit/present path still works after the restore.
        acquire_surface(surface).expect("acquire");
        let color = create_texture(4 | 8, 6, 1280, 720, 1, 1).expect("color");
        let encoder = create_command_encoder().expect("encoder");
        begin_command_list(encoder, None).expect("begin");
        clear_color_texture(encoder, color, [0.0, 0.0, 0.0, 1.0]).expect("clear");
        restore_common(encoder, color);
        let value = submit(encoder).expect("submit");
        assert!(
            wait_for_fence(encoder, value, 5_000_000_000).expect("fence"),
            "submission completed"
        );
        begin_command_list(encoder, None).expect("begin blit");
        blit_surface(encoder, surface, color).expect("blit");
        let value = submit(encoder).expect("submit blit");
        assert!(
            wait_for_fence(encoder, value, 5_000_000_000).expect("blit fence"),
            "blit submission completed"
        );
        present_surface(surface).expect("present");
        evidence(
            "[dx12-fg] fallback probe PASS: released + restored the surface-owned swapchain and \
             presented through it",
        );
        destroy_surface(surface);
        destroy_command_encoder(encoder);
        destroy_probe_window(hwnd);
    }

    #[test]
    #[ignore = "GPU lease: live Ray Regeneration bridge path (G-buffer -> denoiser -> resolve)"]
    fn ray_regen_live_bridge_dispatches_and_reads_back_the_radiance_ring() {
        let _probe = ProbeSession::create();
        let mut camera = [0.0f32; redstone_rt::gbuffer::CAMERA_BLOCK_FLOATS];
        let view_proj: [f32; 16] = [
            1.0 / 16.0,
            0.0,
            0.0,
            0.0,
            0.0,
            1.0 / 16.0,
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
            16.0, 0.0, 0.0, 0.0, 0.0, 16.0, 0.0, 0.0, 0.0, 0.0, 100.0, 0.0, 0.0, 0.0, -50.0, 1.0,
        ];
        camera[0..16].copy_from_slice(&view_proj);
        camera[16..32].copy_from_slice(&inv_view_proj);
        camera[32..48].copy_from_slice(&view_proj);
        // Light -> target = (0,-1,0): the sun is straight above, so the G-buffer's all-sky
        // normal (0,1,0) has N.L = 1 and the direct-diffuse signal is a constant 1.
        camera[83] = 0.0;
        camera[84] = -1.0;
        camera[85] = 0.0;

        rt_gbuffer_configure(true).expect("gbuffer configure");
        rt_denoise_configure(true, 2, 25);
        // RGBA16F colour/visibility/water with UAV usage so the clears can write them.
        // TEXTURE_BINDING | RENDER_ATTACHMENT | UAV (44): cleared as an RTV, read as an SRV.
        let colour = create_texture(44, FMT_RGBA16_FLOAT, 64, 64, 1, 1).expect("colour");
        let visibility = create_texture(44, FMT_RGBA16_FLOAT, 64, 64, 1, 1).expect("visibility");
        let water = create_texture(44, FMT_R32_FLOAT, 64, 64, 1, 1).expect("water");
        let denoised = create_texture(36, FMT_R16_FLOAT, 64, 64, 1, 1).expect("denoised");
        let radiance = create_texture(44, FMT_RGBA16_FLOAT, 64, 64, 1, 1).expect("radiance");
        let reference = create_texture(44, FMT_RGBA16_FLOAT, 64, 64, 1, 1).expect("reference");
        let encoder = create_command_encoder().expect("command encoder");
        for frame in 0..3 {
            begin_command_list(encoder, None).expect("begin");
            clear_color_texture(encoder, colour, [0.5, 0.5, 0.5, 1.0]).expect("clear colour");
            clear_color_texture(encoder, visibility, [1.0, 1.0, 1.0, 1.0])
                .expect("clear visibility");
            clear_color_texture(encoder, water, [0.0, 0.0, 0.0, 0.0]).expect("clear water");
            assert!(
                rt_gbuffer_frame(encoder, colour, visibility, water, &camera, 64, 64)
                    .expect("gbuffer frame"),
                "the guide dispatch must record"
            );
            assert!(
                rt_denoise_dispatch(encoder, visibility, denoised, &camera, 64, 64),
                "frame {frame}: the live Ray Regeneration dispatch must record"
            );
            let value = submit(encoder).expect("submit");
            assert!(
                wait_for_fence(encoder, value, 5_000_000_000).expect("fence wait"),
                "frame {frame}: the RR submission must complete"
            );
        }
        // One radiance-mode frame through the other JNI entry point: same guides, but the signal
        // is the RTGI radiance pair and the resolve divides by dot(albedo, reference).
        begin_command_list(encoder, None).expect("begin radiance");
        clear_color_texture(encoder, radiance, [0.5, 0.5, 0.5, 1.0]).expect("clear radiance");
        clear_color_texture(encoder, reference, [0.5, 0.5, 0.5, 1.0]).expect("clear reference");
        assert!(
            rt_denoise_radiance_dispatch(
                encoder, visibility, radiance, reference, denoised, &camera, 64, 64
            ),
            "the radiance-mode dispatch must record"
        );
        let value = submit(encoder).expect("submit radiance");
        assert!(
            wait_for_fence(encoder, value, 5_000_000_000).expect("radiance fence wait"),
            "the radiance-mode submission must complete"
        );
        let status = rt_denoise_status();
        println!("rr status: {status}");
        assert!(status.contains("dispatches=4"), "{status}");
        assert!(!status.contains("not initialized"), "{status}");
        let radiance = rt_denoise_radiance_stats();
        println!("rr radiance: {radiance}");
        assert!(radiance.contains("rt-radiance slot="), "{radiance}");
        assert!(
            !radiance.contains("no direct-diffuse dispatch yet"),
            "{radiance}"
        );
        assert!(
            radiance.contains("coverage="),
            "radiance stats have no coverage: {radiance}"
        );
        destroy_command_encoder(encoder);
    }

    /// CPU-only profile of the Rust-only overhead around one LOD draw's two JNI calls.
    ///
    /// The game measurement attributes the Rust-vs-C++ gap to the per-draw path; the GPU-side
    /// `cmd` layer has its own leased profile (`draw_path_perf_gpu`). This helper measures the
    /// other Rust-only layers on this machine: the process-wide bridge mutex (taken once per
    /// `pushDescriptors` and once per `drawIndexed`) and the handle-registry lookup every
    /// binding/draw performs. It needs no D3D12 device.
    ///
    /// ```powershell
    /// cd renderer
    /// cargo test --release -p redstone-native bridge_lock_and_handle_lookup -- --ignored --nocapture
    /// ```
    #[test]
    #[ignore = "CPU-only profiling helper; run explicitly with --ignored --nocapture"]
    fn bridge_lock_and_handle_lookup_profile() {
        const N: u64 = 2_000_000;
        for _ in 0..1_000 {
            with_bridge(|_| Ok(())).expect("warm bridge lock");
        }
        let started = std::time::Instant::now();
        for _ in 0..N {
            with_bridge(|_| Ok(())).expect("bridge lock");
        }
        let lock_ns = started.elapsed().as_nanos() as f64 / N as f64;

        let mut table = HandleTable::<u8>::default();
        let handle = table.insert(7);
        let started = std::time::Instant::now();
        let mut sum = 0u64;
        for _ in 0..N {
            sum += u64::from(*table.get(handle).expect("handle lookup"));
        }
        let lookup_ns = started.elapsed().as_nanos() as f64 / N as f64;
        assert_eq!(sum, 7 * N);
        println!(
            "native per-call overhead: bridge lock = {lock_ns:.2} ns; handle lookup = \
             {lookup_ns:.2} ns; 2 locks + 3 lookups per draw ~= {:.1} ns",
            2.0 * lock_ns + 3.0 * lookup_ns
        );
    }

    #[test]
    fn path_trace_rr_outputs_reuse_only_on_a_matching_size() {
        use super::PathTraceRrOutputAction::{Create, Replace, Reuse};
        assert_eq!(path_trace_rr_output_action(None, 640, 480), Create);
        assert_eq!(path_trace_rr_output_action(None, 0, 0), Create);
        assert_eq!(
            path_trace_rr_output_action(Some((640, 480)), 640, 480),
            Reuse
        );
        // Any size change must take the Replace path, which waits the device before dropping
        // the previous outputs; it must never be mistaken for a same-size reuse.
        assert_eq!(
            path_trace_rr_output_action(Some((640, 480)), 1280, 720),
            Replace
        );
        assert_eq!(
            path_trace_rr_output_action(Some((640, 480)), 640, 720),
            Replace
        );
        assert_eq!(
            path_trace_rr_output_action(Some((640, 480)), 1280, 480),
            Replace
        );
        // A zero-size request after a real allocation is not a reuse either: it reaches the
        // Replace path and TextureDescription rejects it instead of returning true with a
        // mismatched-size slot.
        assert_eq!(
            path_trace_rr_output_action(Some((640, 480)), 0, 480),
            Replace
        );
        assert_eq!(
            path_trace_rr_output_action(Some((640, 480)), 640, 0),
            Replace
        );
    }

    #[test]
    fn path_trace_guide_copy_requires_a_same_size_rgba8_preview_target() {
        // Dedicated guide (RGBA8_UNORM, ordinal 6) -> Java preview target: only an exact size and
        // format match may be copied. Everything else keeps the legacy alpha-decoding fallback.
        assert_eq!(
            path_trace_guide_copy_extent(1280, 720, 6, 1280, 720, 6),
            Ok((1280, 720))
        );
        assert_eq!(
            path_trace_guide_copy_extent(1920, 1080, 6, 1920, 1080, 6),
            Ok((1920, 1080))
        );
        for (sw, sh, sf, dw, dh, df) in [
            (1280, 720, 6, 640, 360, 6),   // size changed
            (1280, 720, 6, 1280, 721, 6),  // height mismatch
            (1280, 720, 6, 1280, 720, 10), // preview target is not RGBA8_UNORM
            (1280, 720, 10, 1280, 720, 6), // source is not the RGBA8_UNORM guide
            (0, 720, 6, 0, 720, 6),        // empty guide
            (1280, 0, 6, 1280, 0, 6),      // empty guide
        ] {
            assert!(
                path_trace_guide_copy_extent(sw, sh, sf, dw, dh, df).is_err(),
                "guide copy must refuse {sw}x{sh} fmt={sf} -> {dw}x{dh} fmt={df}"
            );
        }
    }

    #[test]
    fn path_trace_emission_copy_requires_a_same_size_rgba16f_preview_target() {
        // Dedicated primary emission (RGBA16F, ordinal 43) -> Java preview target: only an exact
        // size and format match may be copied. Everything else disables the emission addition.
        assert_eq!(
            path_trace_emission_copy_extent(1280, 720, 43, 1280, 720, 43),
            Ok((1280, 720))
        );
        assert_eq!(
            path_trace_emission_copy_extent(1920, 1080, 43, 1920, 1080, 43),
            Ok((1920, 1080))
        );
        for (sw, sh, sf, dw, dh, df) in [
            (1280, 720, 43, 640, 360, 43),  // size changed
            (1280, 720, 43, 1280, 721, 43), // height mismatch
            (1280, 720, 43, 1280, 720, 6),  // preview target is not RGBA16F
            (1280, 720, 6, 1280, 720, 43),  // source is not the RGBA16F channel
            (0, 720, 43, 0, 720, 43),       // empty channel
            (1280, 0, 43, 1280, 0, 43),     // empty channel
        ] {
            assert!(
                path_trace_emission_copy_extent(sw, sh, sf, dw, dh, df).is_err(),
                "emission copy must refuse {sw}x{sh} fmt={sf} -> {dw}x{dh} fmt={df}"
            );
        }
    }

    #[test]
    fn draw_heap_shared_opt_out_accepts_only_literal_one() {
        // Both parser outcomes: only `"1"` restores the shared session ring; everything else
        // (including unset) leaves the default per-encoder ownership in place.
        assert!(!draw_heap_shared_from_value(None));
        assert!(draw_heap_shared_from_value(Some("1")));
        for other in ["", "0", "true", "yes", "on", "01", " 1", "1 ", "2"] {
            assert!(
                !draw_heap_shared_from_value(Some(other)),
                "{other:?} must leave default per-encoder draw heap ownership on"
            );
        }
    }
}
