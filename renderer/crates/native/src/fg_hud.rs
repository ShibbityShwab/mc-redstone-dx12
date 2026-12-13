//! AMD Frame Generation present-callback HUD (W5.3c).
//!
//! The frozen host's shipped HUD route composites the GUI **after** interpolation: FFX calls the
//! present callback once per presented frame (real and generated), the callback copies
//! `currentBackBuffer` into `outputSwapChainBuffer` and draws the premultiplied HUD over it
//! (`amd_fg.cpp:1043-1240`). The world is interpolated; the GUI stays sharp and is never fed to the
//! frame generator.
//!
//! Hard rules, each learned from the frozen host:
//!
//! 1. **Never touch the swapchain from the callback.** A `GetBuffer` inside the present callback
//!    spins the present thread on generated frames (`amd_fg.cpp:1097-1105`). Everything the
//!    callback needs comes from FFX's `ffxCallbackDescFrameGenerationPresent` or from state built
//!    on the render thread before the frame.
//! 2. **No bridge lock.** The callback runs on FFX's present thread while the render thread holds
//!    the process bridge; it touches only atomics and its own raw COM references.
//! 3. **Arm only after a real compose succeeded.** [`FgHudState::arm`] runs a 16x16 copy+HUD draw
//!    through the real pipeline/descriptor/RTV machinery, reads it back and measures the HUD
//!    mismatch. Only a pass arms the route; a failure is permanent and the blit keeps the HUD
//!    (`composites_hud()` then stays false).
//!
//! The HUD source is a four-slot shadow ring: the game queue copies the live GUI target into the
//! next slot every prepared frame, and the callback samples the last completed copy. Sampling the
//! Java-owned GUI target directly would race the next frame's GUI pass on another queue — the
//! reason the oracle has `amdFgHudShadowCopy` (`:2005-2042`).

#![allow(unsafe_code)] // the callback records raw D3D12 on FFX's command list.

use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::Duration;

use redstone_diag::{counter, evidence};
use redstone_ffx::api::{
    self, CallbackDescFrameGenerationPresent, FFX_API_CALLBACK_DESC_TYPE_FRAMEGENERATION_PRESENT,
    FFX_API_RESOURCE_STATE_COMMON, FFX_API_RESOURCE_STATE_COMPUTE_READ,
    FFX_API_RESOURCE_STATE_COPY_DEST, FFX_API_RESOURCE_STATE_COPY_SRC,
    FFX_API_RESOURCE_STATE_DEPTH_ATTACHMENT, FFX_API_RESOURCE_STATE_GENERIC_READ,
    FFX_API_RESOURCE_STATE_INDIRECT_ARGUMENT, FFX_API_RESOURCE_STATE_PIXEL_COMPUTE_READ,
    FFX_API_RESOURCE_STATE_PIXEL_READ, FFX_API_RESOURCE_STATE_PRESENT,
    FFX_API_RESOURCE_STATE_RENDER_TARGET, FFX_API_RESOURCE_STATE_UNORDERED_ACCESS, FfxApiResource,
};
use redstone_ffx::framegen::PresentCallback;
use redstone_gpu::cmd::{CommandContext, ForeignDispatch};
use redstone_gpu::contracts::BufferDescription;
use redstone_gpu::{
    Buffer, BufferUsage, Device, Fence, GpuFormat, GraphicsPipeline, MapAccess, ResourceUse,
    Texture, TextureDescription, TextureUsage,
};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_CPU_DESCRIPTOR_HANDLE, D3D12_DESCRIPTOR_HEAP_DESC,
    D3D12_DESCRIPTOR_HEAP_FLAG_NONE, D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
    D3D12_DESCRIPTOR_HEAP_TYPE, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
    D3D12_DESCRIPTOR_HEAP_TYPE_RTV, D3D12_GPU_DESCRIPTOR_HANDLE, D3D12_HEAP_FLAG_NONE,
    D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_READBACK, D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    D3D12_RANGE, D3D12_RESOURCE_BARRIER, D3D12_RESOURCE_BARRIER_0,
    D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES, D3D12_RESOURCE_BARRIER_FLAG_NONE,
    D3D12_RESOURCE_BARRIER_TYPE_TRANSITION, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_BUFFER,
    D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST,
    D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT,
    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
    D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATES,
    D3D12_RESOURCE_TRANSITION_BARRIER, D3D12_SHADER_RESOURCE_VIEW_DESC,
    D3D12_SHADER_RESOURCE_VIEW_DESC_0, D3D12_SRV_DIMENSION_TEXTURE2D, D3D12_SUBRESOURCE_FOOTPRINT,
    D3D12_TEX2D_SRV, D3D12_TEXTURE_COPY_LOCATION, D3D12_TEXTURE_COPY_LOCATION_0,
    D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT, D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
    D3D12_TEXTURE_LAYOUT_ROW_MAJOR, D3D12_VIEWPORT, ID3D12CommandAllocator, ID3D12CommandList,
    ID3D12DescriptorHeap, ID3D12Device, ID3D12GraphicsCommandList, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_FORMAT_UNKNOWN,
    DXGI_SAMPLE_DESC,
};
use windows::core::Interface;

/// The oracle's `kHudShadowCount` (`amd_fg.cpp:874`).
pub(crate) const SHADOW_SLOTS: u32 = 4;
/// The synthetic self-test HUD's SRV slot (after the four shadow slots).
const SELFTEST_SRV_SLOT: u32 = SHADOW_SLOTS;
/// Descriptors in the dedicated SRV heap (shadows + the synthetic self-test HUD).
const SRV_SLOTS: u32 = SHADOW_SLOTS + 1;
/// Descriptors in the callback RTV heap: a production ring plus three self-test targets.
const RTV_SLOTS: u32 = 16;
const SELFTEST_WORLD_RTV: u32 = 13;
const SELFTEST_OUTPUT_RTV: u32 = 14;
const SELFTEST_HUD_RTV: u32 = 15;
/// Production RTV ring size (kept below the self-test slots).
const RTV_RING: u32 = 13;
/// `D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING`.
const DEFAULT_COMPONENT_MAPPING: u32 = 0x1688;
/// Self-test target edge.
const SELFTEST_SIZE: u32 = 16;
/// Readback tolerance per 8-bit channel (UNORM rounding of the expected blend).
const SELFTEST_TOLERANCE: i32 = 3;
/// Mismatch budget: at most 0.01 % of the self-test pixels.
const SELFTEST_MAX_MISMATCH_PPM: u32 = 100;
/// PQ self-test tolerance per 10-bit channel (the HLSL and the CPU reference differ by float
/// rounding only; the two-bit alpha channel allows one step).
const SELFTEST_TOLERANCE_PQ: f64 = 6.0 / 1023.0;

/// The callback's counters and route state.
///
/// Shared with FFX's present thread: only atomics and raw COM references are touched there.
pub(crate) struct FgHudState {
    raw_device: ID3D12Device,
    raw_queue: windows::Win32::Graphics::Direct3D12::ID3D12CommandQueue,
    self_test_fence: Fence,
    self_test_value: u64,
    /// The HUD variant of the fullscreen blit PSO (premultiplied `over`) for the back-buffer
    /// format. Retained here so the callback holds its own reference.
    pipeline: Arc<GraphicsPipeline>,
    /// The back buffer is HDR10: the PSO is [`BlitVariant::HudHdr`], the `b1` HDR block is bound
    /// from [`Self::hdr_params`], and the arming self-test asserts PQ codes (`psoHdrHud` math,
    /// `amd_fg.cpp:1171-1199`).
    pq: bool,
    /// The paper-white level the PQ variant converts SDR values at (`b1.paperWhiteNits`).
    paper_white_nits: f32,
    /// The 16-byte `b1` HDR block (`paperWhiteNits, displayPeakNits, hdrEnabled, pad`).
    hdr_params: Option<Buffer>,
    /// Root parameter index of the `b1` CBV (the only CBV the `HudHdr` plan declares).
    b1_root: Option<u32>,
    /// Root parameter index of the SRV descriptor table (0 for the SDR plan, 1 for `HudHdr`).
    srv_root: u32,
    srv_heap: ID3D12DescriptorHeap,
    srv_gpu_base: D3D12_GPU_DESCRIPTOR_HANDLE,
    srv_increment: u32,
    /// Retained for the descriptor memory `rtv_cpu_base` points into (never read directly).
    _rtv_heap: ID3D12DescriptorHeap,
    rtv_cpu_base: D3D12_CPU_DESCRIPTOR_HANDLE,
    rtv_increment: u32,
    next_rtv: AtomicU32,
    shadows: [Option<Texture>; SHADOW_SLOTS as usize],
    /// Raw state of each shadow slot; tracked here because the game-queue copy and the callback's
    /// sampling are two different command streams and the W2 context tracker cannot see both.
    shadow_states: [D3D12_RESOURCE_STATES; SHADOW_SLOTS as usize],
    next_shadow: usize,
    shadow_width: u32,
    shadow_height: u32,
    shadow_format: DXGI_FORMAT,
    /// SRV slot of the last completed shadow copy; `u32::MAX` before the first copy.
    last_slot: AtomicU32,
    armed: AtomicBool,
    failed: AtomicBool,
    presents: AtomicU64,
    copies: AtomicU64,
    draws: AtomicU64,
    failures: AtomicU64,
    shadow_copies: AtomicU64,
    /// Self-test HUD mismatch in parts per million (0 = 0.00 %).
    mismatch_ppm: AtomicU32,
    last_error_logged: AtomicBool,
}

impl FgHudState {
    /// Build the callback machinery for one FG pair: dedicated SRV/RTV heaps, the HUD PSO and the
    /// self-test fence. [`Self::arm`] follows on the render thread.
    pub(crate) fn new(
        device: &Device,
        pipeline: Arc<GraphicsPipeline>,
        pq: bool,
        paper_white_nits: f32,
    ) -> Result<Box<Self>, String> {
        // The root plan depends on the variant (b1 is declared only by `HudHdr`). The fullscreen
        // draws bind CBVs first, then the SRV table, so `b1` is the last CBV.
        let layout = pipeline
            .description()
            .root_signature_plan()
            .map_err(|error| format!("HUD PSO root layout: {error}"))?
            .layout();
        let srv_root = layout.srv_table.unwrap_or(0);
        let b1_root = if pq {
            Some(layout.cbv_count.saturating_sub(1))
        } else {
            None
        };
        let paper_white_nits = if paper_white_nits.is_finite() && paper_white_nits > 0.0 {
            paper_white_nits
        } else {
            203.0
        };
        let hdr_params = if pq {
            let description = BufferDescription::for_buffer(16, 256)
                .map_err(|error| format!("HUD HDR params description: {error}"))?;
            let mut buffer = Buffer::create(device, BufferUsage::UPLOAD, description)
                .map_err(|error| format!("HUD HDR params create: {error}"))?;
            {
                let mut range = buffer
                    .map(MapAccess::Write, 0, 16)
                    .map_err(|error| format!("HUD HDR params map: {error}"))?;
                let bytes = range.as_mut_slice();
                for (index, value) in [paper_white_nits, 0.0, 1.0, 0.0].iter().enumerate() {
                    bytes[index * 4..index * 4 + 4].copy_from_slice(&value.to_le_bytes());
                }
            }
            evidence(format!(
                "[dx12-fg] HUD PQ variant: paperWhite={paper_white_nits:.0} nits srvRoot=\
                 {srv_root} b1Root={b1_root:?}"
            ));
            Some(buffer)
        } else {
            None
        };
        let raw_device = device.raw_device().clone();
        let raw_queue = device.queue().raw().clone();
        let self_test_fence = Fence::create(device, 0)
            .map_err(|error| format!("self-test fence create failed: {error}"))?;
        let srv_heap = create_heap(
            &raw_device,
            SRV_SLOTS,
            D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            true,
        )?;
        let rtv_heap = create_heap(
            &raw_device,
            RTV_SLOTS,
            D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
            false,
        )?;
        // SAFETY: the heaps are live; both calls only read descriptor properties.
        let srv_gpu_base = unsafe { srv_heap.GetGPUDescriptorHandleForHeapStart() };
        // SAFETY: as above.
        let rtv_cpu_base = unsafe { rtv_heap.GetCPUDescriptorHandleForHeapStart() };
        // SAFETY: plain property queries on live objects.
        let srv_increment = unsafe {
            raw_device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)
        };
        // SAFETY: as above.
        let rtv_increment =
            unsafe { raw_device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV) };
        Ok(Box::new(Self {
            raw_device,
            raw_queue,
            self_test_fence,
            self_test_value: 0,
            pipeline,
            pq,
            paper_white_nits,
            hdr_params,
            b1_root,
            srv_root,
            srv_heap,
            srv_gpu_base,
            srv_increment,
            _rtv_heap: rtv_heap,
            rtv_cpu_base,
            rtv_increment,
            next_rtv: AtomicU32::new(0),
            shadows: [const { None }; SHADOW_SLOTS as usize],
            shadow_states: [D3D12_RESOURCE_STATE_COMMON; SHADOW_SLOTS as usize],
            next_shadow: 0,
            shadow_width: 0,
            shadow_height: 0,
            shadow_format: DXGI_FORMAT_R8G8B8A8_UNORM,
            last_slot: AtomicU32::new(u32::MAX),
            armed: AtomicBool::new(false),
            failed: AtomicBool::new(false),
            presents: AtomicU64::new(0),
            copies: AtomicU64::new(0),
            draws: AtomicU64::new(0),
            failures: AtomicU64::new(0),
            shadow_copies: AtomicU64::new(0),
            mismatch_ppm: AtomicU32::new(1_000_000),
            last_error_logged: AtomicBool::new(false),
        }))
    }

    /// Whether the callback will composite the HUD this frame.
    ///
    /// The blit path draws the HUD **only when this is false** — no double HUD and no missing HUD:
    /// the route is armed by a successful real compose (self-test) before the first skip.
    pub(crate) fn composites_hud(&self) -> bool {
        self.armed.load(Ordering::Acquire) && !self.failed.load(Ordering::Acquire)
    }

    pub(crate) fn is_failed(&self) -> bool {
        self.failed.load(Ordering::Acquire)
    }

    pub(crate) fn stats(&self) -> HudStats {
        HudStats {
            presents: self.presents.load(Ordering::Acquire),
            copies: self.copies.load(Ordering::Acquire),
            draws: self.draws.load(Ordering::Acquire),
            failures: self.failures.load(Ordering::Acquire),
            shadow_copies: self.shadow_copies.load(Ordering::Acquire),
            mismatch_ppm: self.mismatch_ppm.load(Ordering::Acquire),
            armed: self.armed.load(Ordering::Acquire),
            failed: self.failed.load(Ordering::Acquire),
        }
    }

    /// The registration FFX needs (`presentCallback` + user context), when the route is healthy.
    pub(crate) fn callback_config(&self) -> Option<PresentCallback> {
        (self.composites_hud() && self.last_slot.load(Ordering::Acquire) != u32::MAX).then_some(
            PresentCallback {
                callback: present_callback,
                user_context: self as *const Self as *mut c_void,
            },
        )
    }

    /// Create the four shadow textures on first use; rebuild when the HUD size/format changes.
    pub(crate) fn ensure_shadows(&mut self, device: &Device, hud: &Texture) -> Result<(), String> {
        let format = hud.dxgi_format();
        if !matches!(
            format,
            DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_R10G10B10A2_UNORM
        ) {
            return Err(format!("HUD format {} has no shadow SRV path", format.0));
        }
        let (width, height) = (hud.width(), hud.height());
        if self.shadows.iter().all(Option::is_some)
            && self.shadow_width == width
            && self.shadow_height == height
            && self.shadow_format == format
        {
            return Ok(());
        }
        device
            .wait_idle(Some(Duration::from_secs(5)))
            .map_err(|error| format!("shadow ring recreate needs device idle: {error}"))?;
        self.shadows = [const { None }; SHADOW_SLOTS as usize];
        self.shadow_states = [D3D12_RESOURCE_STATE_COMMON; SHADOW_SLOTS as usize];
        let gpu_format = gpu_format_for_dxgi(format)?;
        let usage = TextureUsage::from_raw(TextureUsage::COPY_DST | TextureUsage::TEXTURE_BINDING);
        let description = TextureDescription::texture_2d(gpu_format, width.max(1), height.max(1))
            .and_then(|description| description.with_usage(usage))
            .map_err(|error| format!("shadow texture description: {error}"))?;
        let desc = srv_desc(format);
        for slot in 0..SHADOW_SLOTS {
            let shadow = Texture::create(device, &description)
                .map_err(|error| format!("shadow texture create: {error}"))?;
            // SAFETY: the shadow is live and the heap has one descriptor per slot.
            unsafe {
                self.raw_device.CreateShaderResourceView(
                    shadow.raw(),
                    Some(&desc),
                    self.srv_cpu(slot),
                )
            };
            self.shadows[slot as usize] = Some(shadow);
        }
        self.shadow_width = width;
        self.shadow_height = height;
        self.shadow_format = format;
        self.next_shadow = 0;
        self.last_slot.store(u32::MAX, Ordering::Release);
        evidence(format!(
            "[dx12-fg] HUD shadow ring ready: {width}x{height} fmt={} slots={SHADOW_SLOTS} \
             (present-callback source)",
            format.0
        ));
        Ok(())
    }

    /// Copy the live HUD texture into the next shadow slot on the game queue.
    ///
    /// Returns the slot on success; the callback samples it until the next copy. The HUD texture is
    /// Java-owned and rewritten every frame on this queue, which is exactly why the callback must
    /// not sample it directly.
    pub(crate) fn record_shadow_copy(
        &mut self,
        context: &mut CommandContext,
        hud: &Texture,
    ) -> Result<u32, String> {
        if self.is_failed() {
            return Err("HUD callback route failed".to_owned());
        }
        let slot = self.next_shadow % SHADOW_SLOTS as usize;
        let Some(shadow) = self.shadows[slot].as_ref() else {
            return Err("HUD shadow ring is not created".to_owned());
        };
        context
            .transition_texture(hud, ResourceUse::CopySource)
            .map_err(|error| format!("HUD texture to COPY_SOURCE: {error}"))?;
        let before = self.shadow_states[slot];
        {
            let guard = ForeignDispatch::begin(context);
            let Some(list) = guard.command_list() else {
                return Err("HUD shadow copy: no open list".to_owned());
            };
            transition(list, shadow.raw(), before, D3D12_RESOURCE_STATE_COPY_DEST);
            // SAFETY: both textures are live and the ring is rebuilt on any size/format change; the
            // HUD texture is in COPY_SOURCE and the shadow in COPY_DEST on this list.
            unsafe { list.CopyResource(shadow.raw(), hud.raw()) };
            transition(
                list,
                shadow.raw(),
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
            );
        }
        context
            .transition_texture(hud, ResourceUse::Common)
            .map_err(|error| format!("HUD texture back to COMMON: {error}"))?;
        self.shadow_states[slot] = D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
        self.next_shadow = (slot + 1) % SHADOW_SLOTS as usize;
        self.last_slot.store(slot as u32, Ordering::Release);
        self.shadow_copies.fetch_add(1, Ordering::Relaxed);
        Ok(slot as u32)
    }

    /// Run the one-shot self-test compose and arm the route on success.
    pub(crate) fn arm(&mut self, device: &Device) -> Result<(), String> {
        if self.is_failed() {
            return Err("HUD callback route already failed".to_owned());
        }
        if self.armed.load(Ordering::Acquire) {
            return Ok(());
        }
        evidence("[dx12-fg] HUD arm: begin");
        let outcome = self.self_test(device);
        // SAFETY: the self-test waited its private fence before returning, so the queue is idle
        // with respect to the scratch textures (released with the locals below).
        let _ = device.wait_idle(Some(Duration::from_secs(5)));
        match outcome {
            Ok(ppm) => {
                self.mismatch_ppm.store(ppm, Ordering::Release);
                if ppm <= SELFTEST_MAX_MISMATCH_PPM {
                    self.armed.store(true, Ordering::Release);
                    evidence(format!(
                        "[dx12-fg] HUD present callback ARMED by compose self-test: {SELFTEST_SIZE}x\
                         {SELFTEST_SIZE} copy+HUD draw, mismatch={:.2}% (limit 0.01%) pso=0x{:X}; \
                         pq={} paperWhite={:.0} nits; the blit stops drawing the HUD",
                        ppm as f64 / 10_000.0,
                        self.pipeline.pso_identity(false) as usize,
                        u8::from(self.pq),
                        self.paper_white_nits
                    ));
                    Ok(())
                } else {
                    let reason = format!(
                        "self-test HUD mismatch {:.4}% exceeds 0.01%",
                        ppm as f64 / 10_000.0
                    );
                    self.fail(&reason);
                    Err(reason)
                }
            }
            Err(error) => {
                self.fail(&error);
                Err(error)
            }
        }
    }

    /// The real compose self-test: blue world, premultiplied-green HUD, 16x16 output, read back.
    fn self_test(&mut self, device: &Device) -> Result<u32, String> {
        // PQ runs the same compose against a `R10G10B10A2` target (ordinal 48) with the `HudHdr`
        // PSO; the HUD source stays an SDR RGBA8 shadow in both variants.
        let target_ordinal = if self.pq { 48 } else { 6 };
        let gpu_format = GpuFormat::try_new(target_ordinal)
            .map_err(|error| format!("self-test target format: {error}"))?;
        let scratch_usage = TextureUsage::from_raw(
            TextureUsage::RENDER_ATTACHMENT
                | TextureUsage::COPY_SRC
                | TextureUsage::TEXTURE_BINDING,
        );
        let scratch = TextureDescription::texture_2d(gpu_format, SELFTEST_SIZE, SELFTEST_SIZE)
            .and_then(|description| description.with_usage(scratch_usage))
            .map_err(|error| format!("self-test texture description: {error}"))?;
        let world = Texture::create(device, &scratch)
            .map_err(|error| format!("self-test world texture: {error}"))?;
        let output = Texture::create(device, &scratch)
            .map_err(|error| format!("self-test output texture: {error}"))?;
        // The HUD source is always the SDR RGBA8 GUI/shadow format; only the compose target is
        // HDR10. The `HudHdr` PSO converts the sampled SDR values to PQ.
        let hud_format =
            GpuFormat::try_new(6).map_err(|error| format!("HUD RGBA8 format: {error}"))?;
        let hud_description = TextureDescription::texture_2d(hud_format, 1, 1)
            .and_then(|description| {
                description.with_usage(TextureUsage::from_raw(
                    TextureUsage::RENDER_ATTACHMENT | TextureUsage::TEXTURE_BINDING,
                ))
            })
            .map_err(|error| format!("self-test HUD description: {error}"))?;
        let hud = Texture::create(device, &hud_description)
            .map_err(|error| format!("self-test HUD texture: {error}"))?;
        // SAFETY: the three textures are live, were created with RENDER_ATTACHMENT usage and their
        // RTV/SRV descriptors live in this state's dedicated heaps.
        unsafe {
            self.raw_device.CreateRenderTargetView(
                world.raw(),
                None,
                self.rtv_cpu(SELFTEST_WORLD_RTV),
            );
            self.raw_device.CreateRenderTargetView(
                output.raw(),
                None,
                self.rtv_cpu(SELFTEST_OUTPUT_RTV),
            );
            self.raw_device
                .CreateRenderTargetView(hud.raw(), None, self.rtv_cpu(SELFTEST_HUD_RTV));
            self.raw_device.CreateShaderResourceView(
                hud.raw(),
                Some(&srv_desc(DXGI_FORMAT_R8G8B8A8_UNORM)),
                self.srv_cpu(SELFTEST_SRV_SLOT),
            );
        }
        // SAFETY: POD creation; the returned COM objects are owned by the locals.
        let allocator: ID3D12CommandAllocator = unsafe {
            self.raw_device
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .map_err(|error| format!("self-test allocator: {error}"))?
        };
        // SAFETY: as above.
        let list: ID3D12GraphicsCommandList = unsafe {
            self.raw_device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)
                .map_err(|error| format!("self-test list: {error}"))?
        };
        let result = (|| -> Result<u32, String> {
            // SAFETY: the list is freshly created/open; the allocator is not in flight.
            unsafe {
                list.Close()
                    .map_err(|error| format!("self-test list close: {error}"))?;
                allocator
                    .Reset()
                    .map_err(|error| format!("self-test allocator reset: {error}"))?;
                list.Reset(&allocator, None)
                    .map_err(|error| format!("self-test list reset: {error}"))?;
            }
            unsafe {
                transition(
                    &list,
                    world.raw(),
                    D3D12_RESOURCE_STATE_COMMON,
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                );
                transition(
                    &list,
                    hud.raw(),
                    D3D12_RESOURCE_STATE_COMMON,
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                );
                let world_clear = if self.pq {
                    let blue = pq_display_codes([0.0, 0.0, 1.0], f64::from(self.paper_white_nits));
                    [blue[0] as f32, blue[1] as f32, blue[2] as f32, 1.0]
                } else {
                    [0.0, 0.0, 1.0, 1.0]
                };
                list.ClearRenderTargetView(self.rtv_cpu(SELFTEST_WORLD_RTV), &world_clear, None);
                list.ClearRenderTargetView(
                    self.rtv_cpu(SELFTEST_HUD_RTV),
                    &[0.0, 0.5, 0.0, 0.5],
                    None,
                );
                transition(
                    &list,
                    world.raw(),
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                    D3D12_RESOURCE_STATE_COMMON,
                );
                transition(
                    &list,
                    hud.raw(),
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                    D3D12_RESOURCE_STATE_COMMON,
                );
            }
            // SAFETY: the PSO/root signature are live and owned by this state; `compose` only
            // records on the passed list.
            let mut params = unsafe { fake_present_params(&world, &output, &list) };
            unsafe { self.compose(&mut params, SELFTEST_SRV_SLOT, false) }
                .map_err(|reason| format!("self-test compose: {reason}"))?;
            // SAFETY: the list is open and the compose recorded copy+HUD.
            unsafe {
                list.Close()
                    .map_err(|error| format!("self-test list close: {error}"))?;
            }
            self.execute_and_wait(&list)?;
            let readback = create_readback(&self.raw_device, SELFTEST_SIZE)?;
            self.copy_to_readback_and_wait(&allocator, &list, &output, &readback, SELFTEST_SIZE)?;
            let bytes = map_readback(&readback, SELFTEST_SIZE)?;
            Ok(if self.pq {
                compare_hud_pq_pixels(&bytes, SELFTEST_SIZE, f64::from(self.paper_white_nits))
            } else {
                compare_hud_pixels(&bytes, SELFTEST_SIZE)
            })
        })();
        drop(world);
        drop(output);
        drop(hud);
        result
    }

    /// Mark the route permanently failed (the blit composite takes over again).
    fn fail(&self, reason: &str) {
        self.failed.store(true, Ordering::Release);
        self.armed.store(false, Ordering::Release);
        counter!("native.framegen.hud.failed").inc();
        if !self.last_error_logged.swap(true, Ordering::Relaxed) {
            evidence(format!(
                "[dx12-fg] HUD present callback FAILED permanently ({reason}); the blit composite \
                 keeps the HUD"
            ));
        }
    }

    fn execute_and_wait(&mut self, list: &ID3D12GraphicsCommandList) -> Result<(), String> {
        self.self_test_value += 1;
        let value = self.self_test_value;
        // SAFETY: the list is closed; the queue and fence are live and belong to this state.
        unsafe {
            let lists =
                [Some(list.cast::<ID3D12CommandList>().map_err(|error| {
                    format!("self-test list cast: {error}")
                })?)];
            self.raw_queue.ExecuteCommandLists(&lists);
            self.raw_queue
                .Signal(self.self_test_fence.raw(), value)
                .map_err(|error| format!("self-test fence signal: {error}"))?;
        }
        self.self_test_fence
            .wait(value, Some(Duration::from_secs(5)))
            .map_err(|error| format!("self-test fence wait: {error}"))
    }

    fn copy_to_readback_and_wait(
        &mut self,
        allocator: &ID3D12CommandAllocator,
        list: &ID3D12GraphicsCommandList,
        output: &Texture,
        readback: &ID3D12Resource,
        size: u32,
    ) -> Result<(), String> {
        // SAFETY: the allocator/list are not in flight (the previous wait completed).
        unsafe {
            allocator
                .Reset()
                .map_err(|error| format!("readback allocator reset: {error}"))?;
            list.Reset(allocator, None)
                .map_err(|error| format!("readback list reset: {error}"))?;
            transition(
                list,
                output.raw(),
                D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            );
            copy_texture_to_buffer(
                list,
                output.raw(),
                readback,
                size,
                size,
                output.dxgi_format(),
            );
            transition(
                list,
                output.raw(),
                D3D12_RESOURCE_STATE_COPY_SOURCE,
                D3D12_RESOURCE_STATE_COMMON,
            );
            list.Close()
                .map_err(|error| format!("readback list close: {error}"))?;
            let lists =
                [Some(list.cast::<ID3D12CommandList>().map_err(|error| {
                    format!("readback list cast: {error}")
                })?)];
            self.raw_queue.ExecuteCommandLists(&lists);
            self.self_test_value += 1;
            let value = self.self_test_value;
            self.raw_queue
                .Signal(self.self_test_fence.raw(), value)
                .map_err(|error| format!("readback fence signal: {error}"))?;
            self.self_test_fence
                .wait(value, Some(Duration::from_secs(5)))
                .map_err(|error| format!("readback fence wait: {error}"))
        }
    }

    /// Record one present-callback compose on FFX's command list.
    ///
    /// `srv_slot` selects the HUD source (production: the last shadow; self-test: the synthetic
    /// HUD). `count` controls the production counters (the self-test does not advance them).
    unsafe fn compose(
        &self,
        params: &mut CallbackDescFrameGenerationPresent,
        srv_slot: u32,
        count: bool,
    ) -> Result<(), &'static str> {
        if params.command_list.is_null() || params.output_swap_chain_buffer.resource.is_null() {
            return Err("callback has no command list/output buffer");
        }
        // COM interface wrappers are `repr(transparent)` over the interface pointer, so a raw
        // pointer must become a borrowed wrapper from the *pointer variable* (windows-rs
        // `from_raw_borrowed`), never by casting the COM pointer itself: that would read the
        // object's vtable word as the wrapper and fault in AddRef/Release.
        let command_list_raw = params.command_list;
        // SAFETY: FFX supplies a live command list for the duration of the callback.
        let Some(list) =
            (unsafe { ID3D12GraphicsCommandList::from_raw_borrowed(&command_list_raw) })
        else {
            return Err("callback command list is null");
        };
        let dst_raw = params.output_swap_chain_buffer.resource;
        // SAFETY: FFX supplies a live output resource for the duration of the callback.
        let Some(dst) = (unsafe { ID3D12Resource::from_raw_borrowed(&dst_raw) }) else {
            return Err("callback output resource is null");
        };
        let src_raw = params.current_back_buffer.resource;
        // SAFETY: FFX supplies a live current-back-buffer resource (or null).
        let src = unsafe { ID3D12Resource::from_raw_borrowed(&src_raw) };
        let dst_state = d3d12_state(params.output_swap_chain_buffer.state);
        let src_state = d3d12_state(params.current_back_buffer.state);
        // FFX fills both callback resources' descriptions; use them for the viewport/scissor
        // instead of issuing a resource query on the present thread (the callback is not allowed
        // to make extra swapchain/resource queries).
        let width = params.output_swap_chain_buffer.description.width_or_size;
        let height = params.output_swap_chain_buffer.description.height_or_stride;
        if width == 0 || height == 0 {
            return Err("callback output description is empty");
        }
        if src.is_some()
            && (params.current_back_buffer.description.width_or_size != width
                || params.current_back_buffer.description.height_or_stride != height)
        {
            return Err("current/output swapchain buffer mismatch");
        }
        let copied = match src {
            Some(src) if !std::ptr::eq(src, dst) => {
                transition(list, dst, dst_state, D3D12_RESOURCE_STATE_COPY_DEST);
                transition(list, src, src_state, D3D12_RESOURCE_STATE_COPY_SOURCE);
                // SAFETY: both resources are live and in the required states; CopyResource needs
                // identical dimensions/format (validated above).
                unsafe { list.CopyResource(dst, src) };
                transition(list, src, D3D12_RESOURCE_STATE_COPY_SOURCE, src_state);
                transition(
                    list,
                    dst,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                );
                true
            }
            _ => {
                transition(list, dst, dst_state, D3D12_RESOURCE_STATE_RENDER_TARGET);
                false
            }
        };
        let rtv_slot = self.next_rtv.fetch_add(1, Ordering::Relaxed) % RTV_RING;
        // SAFETY: the RTV descriptor is inside this state's live heap and the output resource is
        // live; the default view uses the resource format.
        unsafe {
            self.raw_device
                .CreateRenderTargetView(dst, None, self.rtv_cpu(rtv_slot));
            let rtv = self.rtv_cpu(rtv_slot);
            let viewport = D3D12_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: width as f32,
                Height: height as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            };
            let scissor = RECT {
                left: 0,
                top: 0,
                right: width as i32,
                bottom: height as i32,
            };
            list.OMSetRenderTargets(
                1,
                Some(&rtv as *const D3D12_CPU_DESCRIPTOR_HANDLE),
                false,
                None,
            );
            list.RSSetViewports(&[viewport]);
            list.RSSetScissorRects(&[scissor]);
            list.SetDescriptorHeaps(&[Some(self.srv_heap.clone())]);
            list.SetGraphicsRootSignature(self.pipeline.root().raw());
            list.SetPipelineState(self.pipeline.pso(false));
            list.IASetPrimitiveTopology(
                windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
            );
            // `HudHdr` declares its `b1` HDR block (paper white / peak / enabled) as a root CBV; the
            // SDR `Hud` plan declares no CBV and keeps the table at root 0, byte-identical to W5.3c.
            if let (Some(root), Some(params)) = (self.b1_root, self.hdr_params.as_ref()) {
                list.SetGraphicsRootConstantBufferView(root, params.gpu_virtual_address());
            }
            list.SetGraphicsRootDescriptorTable(
                self.srv_root,
                D3D12_GPU_DESCRIPTOR_HANDLE {
                    ptr: self.srv_gpu_base.ptr
                        + (u64::from(srv_slot) * u64::from(self.srv_increment)),
                },
            );
            list.DrawInstanced(3, 1, 0, 0);
            transition(list, dst, D3D12_RESOURCE_STATE_RENDER_TARGET, dst_state);
        }
        if count {
            self.presents.fetch_add(1, Ordering::Relaxed);
            if copied {
                self.copies.fetch_add(1, Ordering::Relaxed);
            }
            self.draws.fetch_add(1, Ordering::Relaxed);
        }
        Ok(())
    }

    fn srv_cpu(&self, slot: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        // SAFETY: the heap is live and every call site uses a constant below `SRV_SLOTS`.
        let base = unsafe { self.srv_heap.GetCPUDescriptorHandleForHeapStart() };
        D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: base.ptr + (slot as usize) * self.srv_increment as usize,
        }
    }

    fn rtv_cpu(&self, slot: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: self.rtv_cpu_base.ptr + (slot as usize) * self.rtv_increment as usize,
        }
    }

    /// Probe helper: run the real callback compose (last shadow copy) over `world` into `output`,
    /// submit it, wait, and return the first readback pixel.
    ///
    /// This exercises the exact production code path (copy + premultiplied HUD draw) and lets the
    /// hidden-window probe assert the composited pixels after interpolation without reading the
    /// FFX-owned presented buffer.
    #[cfg(test)]
    pub(crate) fn compose_shadow_for_test(
        &mut self,
        device: &Device,
        world: &Texture,
        output: &Texture,
        count: bool,
    ) -> Result<[u8; 4], String> {
        let size = world.width().min(output.width());
        if size == 0 || world.height() != output.height() {
            return Err("compose_shadow_for_test needs matching non-zero targets".to_owned());
        }
        // SAFETY: POD creation; the returned COM objects are owned by the locals.
        let allocator: ID3D12CommandAllocator = unsafe {
            self.raw_device
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .map_err(|error| format!("probe compose allocator: {error}"))?
        };
        // SAFETY: as above.
        let list: ID3D12GraphicsCommandList = unsafe {
            self.raw_device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)
                .map_err(|error| format!("probe compose list: {error}"))?
        };
        // SAFETY: the fresh list is open; the probe targets are live.
        unsafe {
            list.Close()
                .map_err(|error| format!("probe compose close: {error}"))?;
            allocator
                .Reset()
                .map_err(|error| format!("probe compose allocator reset: {error}"))?;
            list.Reset(&allocator, None)
                .map_err(|error| format!("probe compose reset: {error}"))?;
            // Blue world, matching the self-test's expected blend (PQ codes for the PQ variant).
            let world_clear = if self.pq {
                let blue = pq_display_codes([0.0, 0.0, 1.0], f64::from(self.paper_white_nits));
                [blue[0] as f32, blue[1] as f32, blue[2] as f32, 1.0]
            } else {
                [0.0, 0.0, 1.0, 1.0]
            };
            self.raw_device
                .CreateRenderTargetView(world.raw(), None, self.rtv_cpu(12));
            transition(
                &list,
                world.raw(),
                D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_STATE_RENDER_TARGET,
            );
            list.ClearRenderTargetView(self.rtv_cpu(12), &world_clear, None);
            transition(
                &list,
                world.raw(),
                D3D12_RESOURCE_STATE_RENDER_TARGET,
                D3D12_RESOURCE_STATE_COMMON,
            );
        }
        let slot = self.last_slot.load(Ordering::Acquire);
        if slot == u32::MAX || slot >= SHADOW_SLOTS {
            return Err("no HUD shadow copy for compose_shadow_for_test".to_owned());
        }
        // SAFETY: the probe keeps every object alive through the submission; the helper only
        // records on this list.
        let mut params = unsafe { fake_present_params(world, output, &list) };
        unsafe { self.compose(&mut params, slot, count) }
            .map_err(|reason| format!("probe compose: {reason}"))?;
        // SAFETY: the list is open and the compose recorded copy+HUD.
        unsafe {
            list.Close()
                .map_err(|error| format!("probe compose close: {error}"))?;
        }
        self.execute_and_wait(&list)?;
        let readback = create_readback(&self.raw_device, size)?;
        self.copy_to_readback_and_wait(&allocator, &list, output, &readback, size)?;
        let bytes = map_readback(&readback, size)?;
        // SAFETY: the readback completed and the queue is idle for the scratch objects.
        let _ = device.wait_idle(Some(Duration::from_secs(5)));
        if bytes.len() < 4 {
            return Err("probe compose readback too small".to_owned());
        }
        Ok([bytes[0], bytes[1], bytes[2], bytes[3]])
    }
}

/// The callback's counter snapshot.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct HudStats {
    pub presents: u64,
    pub copies: u64,
    pub draws: u64,
    pub failures: u64,
    pub shadow_copies: u64,
    pub mismatch_ppm: u32,
    pub armed: bool,
    pub failed: bool,
}

/// The present callback (`amd_fg.cpp:1043`).
///
/// Returns `FFX_API_RETURN_OK` even after an internal failure so a broken HUD draw cannot make the
/// provider drop a whole frame; the failure marks the route failed, the next configure stops
/// registering this callback, and the blit draws the HUD again.
unsafe extern "system" fn present_callback(
    params: *mut CallbackDescFrameGenerationPresent,
    user_context: *mut c_void,
) -> u32 {
    if params.is_null() || user_context.is_null() {
        return api::FFX_API_RETURN_ERROR_PARAMETER;
    }
    // SAFETY: the provider passes the pointer registered in `ffxConfigureDescFrameGeneration`
    // (`self`), which outlives the FG contexts.
    let state: &FgHudState = unsafe { &*(user_context as *const FgHudState) };
    // SAFETY: FFX owns the descriptor for the duration of the callback.
    let params: &mut CallbackDescFrameGenerationPresent = unsafe { &mut *params };
    let slot = state.last_slot.load(Ordering::Acquire);
    if slot == u32::MAX || slot >= SHADOW_SLOTS {
        state.presents.fetch_add(1, Ordering::Relaxed);
        state.failures.fetch_add(1, Ordering::Relaxed);
        state.fail("no HUD shadow copy before the present callback");
        return api::FFX_API_RETURN_OK;
    }
    // SAFETY: the helper only records on FFX's list and uses this state's live resources.
    match unsafe { state.compose(params, slot, true) } {
        Ok(()) => api::FFX_API_RETURN_OK,
        Err(reason) => {
            state.failures.fetch_add(1, Ordering::Relaxed);
            state.fail(reason);
            api::FFX_API_RETURN_OK
        }
    }
}

/// Build the synthetic callback descriptor used by the self-test and the native probe.
///
/// # Safety
///
/// `world`, `output` and `command_list` must stay live for the duration of the compose.
pub(crate) unsafe fn fake_present_params(
    world: &Texture,
    output: &Texture,
    command_list: &ID3D12GraphicsCommandList,
) -> CallbackDescFrameGenerationPresent {
    // SAFETY: the textures are live; the helper only calls GetDesc.
    let make = |texture: &Texture| unsafe {
        api::resource_from_dx12(
            windows::core::Interface::as_raw(texture.raw()),
            FFX_API_RESOURCE_STATE_COMMON,
        )
    };
    CallbackDescFrameGenerationPresent {
        header: api::FfxApiHeader {
            r#type: FFX_API_CALLBACK_DESC_TYPE_FRAMEGENERATION_PRESENT,
            next: std::ptr::null_mut(),
        },
        device: std::ptr::null_mut(),
        command_list: command_list.as_raw(),
        current_back_buffer: make(world),
        current_ui: FfxApiResource::default(),
        output_swap_chain_buffer: make(output),
        is_generated_frame: 1,
        frame_id: 0,
    }
}

/// Map one FFX resource state to the D3D12 state the callback's barriers declare.
fn d3d12_state(state: u32) -> D3D12_RESOURCE_STATES {
    if state & FFX_API_RESOURCE_STATE_RENDER_TARGET != 0 {
        D3D12_RESOURCE_STATE_RENDER_TARGET
    } else if state & FFX_API_RESOURCE_STATE_DEPTH_ATTACHMENT != 0 {
        windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATE_DEPTH_WRITE
    } else if state & FFX_API_RESOURCE_STATE_UNORDERED_ACCESS != 0 {
        windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATE_UNORDERED_ACCESS
    } else if state & FFX_API_RESOURCE_STATE_COPY_DEST != 0 {
        D3D12_RESOURCE_STATE_COPY_DEST
    } else if state & FFX_API_RESOURCE_STATE_COPY_SRC != 0 {
        D3D12_RESOURCE_STATE_COPY_SOURCE
    } else if state & FFX_API_RESOURCE_STATE_INDIRECT_ARGUMENT != 0 {
        D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT
    } else if state & FFX_API_RESOURCE_STATE_PRESENT != 0 {
        D3D12_RESOURCE_STATE_PRESENT
    } else if state & FFX_API_RESOURCE_STATE_PIXEL_COMPUTE_READ != 0 {
        D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
    } else if state & FFX_API_RESOURCE_STATE_PIXEL_READ != 0 {
        D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE
    } else if state & FFX_API_RESOURCE_STATE_COMPUTE_READ != 0 {
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
    } else {
        debug_assert!(
            state == FFX_API_RESOURCE_STATE_COMMON || state == FFX_API_RESOURCE_STATE_GENERIC_READ,
            "unmapped FFX resource state {state:#x}"
        );
        D3D12_RESOURCE_STATE_COMMON
    }
}

fn gpu_format_for_dxgi(format: DXGI_FORMAT) -> Result<GpuFormat, String> {
    match format {
        DXGI_FORMAT_R8G8B8A8_UNORM => GpuFormat::try_new(6),
        DXGI_FORMAT_R10G10B10A2_UNORM => GpuFormat::try_new(48),
        other => return Err(format!("DXGI format {} has no shadow path", other.0)),
    }
    .map_err(|error| format!("gpu format: {error}"))
}

fn create_heap(
    device: &ID3D12Device,
    descriptors: u32,
    heap_type: D3D12_DESCRIPTOR_HEAP_TYPE,
    shader_visible: bool,
) -> Result<ID3D12DescriptorHeap, String> {
    let description = D3D12_DESCRIPTOR_HEAP_DESC {
        Type: heap_type,
        NumDescriptors: descriptors,
        Flags: if shader_visible {
            D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE
        } else {
            D3D12_DESCRIPTOR_HEAP_FLAG_NONE
        },
        NodeMask: 0,
    };
    // SAFETY: POD descriptor; the device is live.
    unsafe { device.CreateDescriptorHeap(&description) }
        .map_err(|error| format!("descriptor heap create: {error}"))
}

fn srv_desc(format: DXGI_FORMAT) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: format,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: DEFAULT_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV {
                MostDetailedMip: 0,
                MipLevels: 1,
                ResourceMinLODClamp: 0.0,
                PlaneSlice: 0,
            },
        },
    }
}

fn readback_pitch(size: u32) -> u32 {
    (size * 4).div_ceil(256) * 256
}

fn create_readback(device: &ID3D12Device, size: u32) -> Result<ID3D12Resource, String> {
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_READBACK,
        ..Default::default()
    };
    let description = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Alignment: 0,
        Width: u64::from(readback_pitch(size)) * u64::from(size),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_UNKNOWN,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_NONE,
    };
    let mut resource: Option<ID3D12Resource> = None;
    // SAFETY: POD descriptors; a READBACK heap requires the COPY_DEST initial state.
    unsafe {
        device
            .CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &description,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut resource,
            )
            .map_err(|error| format!("readback buffer create: {error}"))?;
    }
    resource.ok_or_else(|| "readback buffer create returned null".to_owned())
}

fn copy_texture_to_buffer(
    list: &ID3D12GraphicsCommandList,
    texture: &ID3D12Resource,
    buffer: &ID3D12Resource,
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
) {
    let destination = D3D12_TEXTURE_COPY_LOCATION {
        pResource: ManuallyDrop::new(Some(buffer.clone())),
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: 0,
                Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                    Format: format,
                    Width: width,
                    Height: height,
                    Depth: 1,
                    RowPitch: readback_pitch(width),
                },
            },
        },
    };
    let source = D3D12_TEXTURE_COPY_LOCATION {
        pResource: ManuallyDrop::new(Some(texture.clone())),
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            SubresourceIndex: 0,
        },
    };
    // SAFETY: the texture is in COPY_SOURCE, the buffer is a READBACK buffer in COPY_DEST, the
    // footprint matches the texture and the list is open.
    unsafe { list.CopyTextureRegion(&destination, 0, 0, 0, &source, None) };
    // SAFETY: each location took one AddRef through `clone`; release those references.
    unsafe {
        drop(ManuallyDrop::into_inner(std::ptr::read(
            &destination.pResource,
        )));
        drop(ManuallyDrop::into_inner(std::ptr::read(&source.pResource)));
    }
}

fn map_readback(buffer: &ID3D12Resource, size: u32) -> Result<Vec<u8>, String> {
    let mut mapped: *mut c_void = std::ptr::null_mut();
    let range = D3D12_RANGE { Begin: 0, End: 0 };
    // SAFETY: the buffer is a READBACK resource, the GPU copy completed and the subresource is 0.
    unsafe {
        buffer
            .Map(0, Some(&range), Some(&mut mapped))
            .map_err(|error| format!("readback map: {error}"))?;
    }
    let total = (readback_pitch(size) * size) as usize;
    // SAFETY: the mapping is `total` bytes and stays valid until Unmap.
    let bytes = unsafe { std::slice::from_raw_parts(mapped as *const u8, total) }.to_vec();
    let no_write = D3D12_RANGE { Begin: 0, End: 0 };
    // SAFETY: the mapping came from Map on this buffer.
    unsafe { buffer.Unmap(0, Some(&no_write)) };
    Ok(bytes)
}

fn compare_hud_pixels(bytes: &[u8], size: u32) -> u32 {
    let pitch = readback_pitch(size) as usize;
    // Expected: HUD (0, 0.5, 0, 0.5) premultiplied over a blue (0, 0, 1, 1) world:
    // out.rgb = src.rgb + dst.rgb * (1 - src.a) = (0, 0.5, 0.5), alpha 1.
    let expected = [0i32, 128, 128, 255];
    let mut bad = 0u32;
    for y in 0..size as usize {
        for x in 0..size as usize {
            let at = y * pitch + x * 4;
            let pixel = &bytes[at..at + 4];
            if expected
                .iter()
                .zip(pixel)
                .any(|(want, got)| (*got as i32 - want).abs() > SELFTEST_TOLERANCE)
            {
                bad += 1;
            }
        }
    }
    let total = size * size;
    if total == 0 {
        return 1_000_000;
    }
    (bad as u64 * 1_000_000 / u64::from(total)) as u32
}

/// The PQ transfer the `HudHdr` PSO applies (`kHdrPrelude`), as CPU reference math.
///
/// Straight SDR → sRGB EOTF → Rec.709→Rec.2020 → × paper white → SMPTE ST 2084. The HLSL works in
/// `f32`; this reference uses `f64` and the same coefficients, so the tolerance only covers GPU
/// rounding and the 10-bit quantisation.
fn pq_srgb_to_linear(value: f64) -> f64 {
    if value <= 0.0 {
        0.0
    } else if value >= 1.0 {
        1.0
    } else if value <= 0.04045 {
        value / 12.92
    } else {
        ((value + 0.055) / 1.055).powf(2.4)
    }
}

fn pq_linear_to_pq(nits: f64) -> f64 {
    let m1 = 0.159_301_757_812_5_f64;
    let m2 = 78.843_75_f64;
    let c1 = 0.835_937_5_f64;
    let c2 = 18.851_562_5_f64;
    let c3 = 18.687_5_f64;
    let y = nits.max(0.0) / 10_000.0;
    let yp = y.powf(m1);
    ((c1 + c2 * yp) / (1.0 + c3 * yp)).max(0.0).powf(m2)
}

/// PQ codes the `HudHdr` PSO writes for one straight SDR colour at `paper_white_nits`.
pub(crate) fn pq_display_codes(straight: [f32; 3], paper_white_nits: f64) -> [f64; 3] {
    let linear = straight.map(|channel| pq_srgb_to_linear(f64::from(channel)));
    let rec2020 = [
        linear[0] * 0.627_404_0 + linear[1] * 0.329_282_0 + linear[2] * 0.043_313_6,
        linear[0] * 0.069_097_0 + linear[1] * 0.919_540_0 + linear[2] * 0.011_361_2,
        linear[0] * 0.016_391_6 + linear[1] * 0.088_013_2 + linear[2] * 0.895_595_0,
    ];
    rec2020.map(|channel| pq_linear_to_pq(channel * paper_white_nits))
}

/// Strictly self-contained PQ variant of [`compare_hud_pixels`].
///
/// The self-test composites a premultiplied green SDR HUD (`0, 0.5, 0, 0.5`) over a blue world
/// with the `(ONE, INV_SRC_ALPHA)` blend. The `HudHdr` PSO converts the de-premultiplied source to
/// PQ and premultiplies by alpha, so the output is the PQ-space blend
/// `pq(green) * 0.5 + pq(blue) * 0.5`, alpha 1.
fn compare_hud_pq_pixels(bytes: &[u8], size: u32, paper_white_nits: f64) -> u32 {
    let green = pq_display_codes([0.0, 1.0, 0.0], paper_white_nits);
    let blue = pq_display_codes([0.0, 0.0, 1.0], paper_white_nits);
    let expected = [
        0.5 * green[0] + 0.5 * blue[0],
        0.5 * green[1] + 0.5 * blue[1],
        0.5 * green[2] + 0.5 * blue[2],
    ];
    let pitch = readback_pitch(size) as usize;
    let mut bad = 0u32;
    for y in 0..size as usize {
        for x in 0..size as usize {
            let at = y * pitch + x * 4;
            let pixel = &bytes[at..at + 4];
            let word = u32::from_le_bytes([pixel[0], pixel[1], pixel[2], pixel[3]]);
            let codes = [
                f64::from(word & 0x3ff) / 1023.0,
                f64::from((word >> 10) & 0x3ff) / 1023.0,
                f64::from((word >> 20) & 0x3ff) / 1023.0,
            ];
            let alpha = f64::from((word >> 30) & 0x3) / 3.0;
            let rgb_bad = expected
                .iter()
                .zip(codes.iter())
                .any(|(want, got)| (got - want).abs() > SELFTEST_TOLERANCE_PQ);
            let alpha_bad = (alpha - 1.0).abs() > 1.0 / 3.0;
            if rgb_bad || alpha_bad {
                bad += 1;
            }
        }
    }
    let total = size * size;
    if total == 0 {
        return 1_000_000;
    }
    (bad as u64 * 1_000_000 / u64::from(total)) as u32
}

/// One transition barrier for a raw resource.
fn transition(
    list: &ID3D12GraphicsCommandList,
    resource: &ID3D12Resource,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
) {
    let transition = D3D12_RESOURCE_TRANSITION_BARRIER {
        pResource: ManuallyDrop::new(Some(resource.clone())),
        Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
        StateBefore: before,
        StateAfter: after,
    };
    let barrier = D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: ManuallyDrop::new(transition),
        },
    };
    // SAFETY: the barrier owns one COM reference for the call; the list is open.
    unsafe { list.ResourceBarrier(std::slice::from_ref(&barrier)) };
    // SAFETY: the only constructed variant is a transition barrier; move the ManuallyDrop out and
    // release the reference it holds.
    unsafe {
        let transition = ManuallyDrop::into_inner(std::ptr::read(&barrier.Anonymous.Transition));
        drop(ManuallyDrop::into_inner(transition.pResource));
    }
}
