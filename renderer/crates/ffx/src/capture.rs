//! Shared frame capture: the 98-float camera contract, R32F depth copy and R16G16F
//! camera-motion-vector compute pass.
//!
//! Ported from `native/src/ngx_dlss_render.{h,cpp}` (`kMvShader:294-345`,
//! `buildComputePipeline:347-462`, `captureFrame:779-980`, `captureDepthOnly:1543-1577`).
//! The JNI names stay `dx12Dlss*` for ABI v1; the implementation is neutral (FSR4/FG/RR all
//! consume it) and lives here because W5.2 owns the capture + FSR4 handoff.
//!
//! Contract:
//! * 98 floats: viewProj, invViewProj, invViewProjJittered, proj, invProj, camera basis,
//!   near/far/fov/aspect, jitter pixels (`ngx_dlss_render.h:56-73`).
//! * One 8x8 compute pass writes an R32_FLOAT depth copy and R16G16_FLOAT pixel-space MVs.
//! * The first frame has no previous view-projection, so it emits exactly zero MVs and stores
//!   `prev = cur`; a synthetic (depth-only) frame never advances the previous matrix.
//! * Capture textures live per command-list slot (3 slots, the W2 ring depth).
//! * The capture also owns the shared camera-motion metric and per-stage reset pulse
//!   ([`crate::motion::SharedMotionPulse`], `rt_motion_policy` / `ngxDlssMotionTakeReset`):
//!   it is computed from the exact `curVP`/`prevVP`/`invVP` the MV shader uses, once per
//!   captured frame, and every temporal stage queries its own history through
//!   [`FrameCapture::take_motion_reset`].

#![allow(unsafe_code)] // the MV pass is raw D3D12; every pointer is scoped to one call.

use redstone_diag::evidence;
use redstone_gpu::{
    DEFAULT_WAIT_TIMEOUT, Device, GpuFormat, Texture, TextureDescription, TextureUsage,
};
use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::ptr;

use crate::motion::{
    MotionEstimate, MotionInputs, MotionPolicyConfig, MotionStage, SharedMotionPulse,
};
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::{
    D3D_ROOT_SIGNATURE_VERSION_1, D3D12_COMPUTE_PIPELINE_STATE_DESC, D3D12_CPU_DESCRIPTOR_HANDLE,
    D3D12_DESCRIPTOR_HEAP_DESC, D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
    D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, D3D12_DESCRIPTOR_RANGE,
    D3D12_DESCRIPTOR_RANGE_TYPE_SRV, D3D12_DESCRIPTOR_RANGE_TYPE_UAV, D3D12_GPU_DESCRIPTOR_HANDLE,
    D3D12_RESOURCE_BARRIER, D3D12_RESOURCE_BARRIER_0, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
    D3D12_RESOURCE_BARRIER_FLAG_NONE, D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
    D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE,
    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
    D3D12_RESOURCE_STATES, D3D12_RESOURCE_TRANSITION_BARRIER, D3D12_ROOT_CONSTANTS,
    D3D12_ROOT_DESCRIPTOR_TABLE, D3D12_ROOT_PARAMETER, D3D12_ROOT_PARAMETER_0,
    D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS, D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
    D3D12_ROOT_SIGNATURE_DESC, D3D12_ROOT_SIGNATURE_FLAG_NONE, D3D12_SHADER_RESOURCE_VIEW_DESC,
    D3D12_SHADER_VISIBILITY_ALL, D3D12_SRV_DIMENSION_TEXTURE2D, D3D12_TEX2D_SRV,
    D3D12_UAV_DIMENSION_TEXTURE2D, D3D12_UNORDERED_ACCESS_VIEW_DESC, D3D12SerializeRootSignature,
    ID3D12DescriptorHeap, ID3D12GraphicsCommandList, ID3D12PipelineState, ID3D12Resource,
    ID3D12RootSignature,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R16G16_FLOAT, DXGI_FORMAT_R32_FLOAT};

const CAPTURE_SLOTS: usize = 3;
const FLOATS: usize = 98;
const R32F_ORDINAL: u32 = 44;
const R16G16F_ORDINAL: u32 = 41;

/// `D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING` (`0x1688`), expanded to a `u32`.
const DEFAULT_COMPONENT_MAPPING: u32 = 0x1688;

/// One parsed 98-float capture block (row-major / row-vector convention).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CameraCapture {
    pub view_proj: [f32; 16],
    pub inv_view_proj: [f32; 16],
    pub inv_view_proj_jittered: [f32; 16],
    pub proj: [f32; 16],
    pub inv_proj: [f32; 16],
    pub camera_pos: [f32; 3],
    pub camera_up: [f32; 3],
    pub camera_right: [f32; 3],
    pub camera_fwd: [f32; 3],
    pub near: f32,
    pub far: f32,
    pub fov_y: f32,
    pub aspect: f32,
    pub jitter: (f32, f32),
}

impl CameraCapture {
    /// Parse and validate the Java 98-float block.
    pub fn parse(data: &[f32]) -> Result<Self, CaptureError> {
        if data.len() < FLOATS {
            return Err(CaptureError::Camera {
                reason: format!("block has {} floats, need {FLOATS}", data.len()),
            });
        }
        if let Some(index) = data[..FLOATS].iter().position(|value| !value.is_finite()) {
            return Err(CaptureError::Camera {
                reason: format!("float[{index}] is not finite"),
            });
        }
        let matrix = |offset: usize| -> [f32; 16] {
            let mut out = [0.0; 16];
            out.copy_from_slice(&data[offset..offset + 16]);
            out
        };
        let vec3 =
            |offset: usize| -> [f32; 3] { [data[offset], data[offset + 1], data[offset + 2]] };
        let camera = Self {
            view_proj: matrix(0),
            inv_view_proj: matrix(16),
            inv_view_proj_jittered: matrix(32),
            proj: matrix(48),
            inv_proj: matrix(64),
            camera_pos: vec3(80),
            camera_up: vec3(83),
            camera_right: vec3(86),
            camera_fwd: vec3(89),
            near: data[92],
            far: data[93],
            fov_y: data[94],
            aspect: data[95],
            jitter: (data[96], data[97]),
        };
        if camera.near <= 0.0 {
            return Err(CaptureError::Camera {
                reason: format!("cameraNear {} is not positive", camera.near),
            });
        }
        if camera.far <= camera.near {
            return Err(CaptureError::Camera {
                reason: format!("cameraFar {} <= near {}", camera.far, camera.near),
            });
        }
        if !(0.05..3.1).contains(&camera.fov_y) {
            return Err(CaptureError::Camera {
                reason: format!("cameraFovY {} is outside (0.05, 3.1)", camera.fov_y),
            });
        }
        if camera.aspect <= 0.0 {
            return Err(CaptureError::Camera {
                reason: format!("cameraAspectRatio {} is not positive", camera.aspect),
            });
        }
        Ok(camera)
    }

    /// Identity matrices for the depth-only fallback: curVP == prevVP, so MVs are exactly zero.
    pub fn depth_only(aspect: f32) -> Self {
        let identity = [
            1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
        ];
        Self {
            view_proj: identity,
            inv_view_proj: identity,
            inv_view_proj_jittered: identity,
            proj: identity,
            inv_proj: identity,
            camera_pos: [0.0; 3],
            camera_up: [0.0, 1.0, 0.0],
            camera_right: [1.0, 0.0, 0.0],
            camera_fwd: [0.0, 0.0, -1.0],
            near: 0.05,
            far: 1024.0,
            fov_y: 1.221_730_5,
            aspect,
            jitter: (0.0, 0.0),
        }
    }
}

/// The last successful capture's metadata.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CapturedFrame {
    pub slot: usize,
    pub frame_id: u64,
    pub render: (u32, u32),
    pub out: (u32, u32),
    pub camera: CameraCapture,
    pub synthetic_mv: bool,
}

/// Borrowed capture resources for one frame.
#[derive(Debug)]
pub struct CapturedView<'a> {
    pub depth: &'a Texture,
    pub mv: &'a Texture,
    pub frame: CapturedFrame,
}

#[derive(Debug, thiserror::Error)]
pub enum CaptureError {
    #[error("capture shader is unavailable (dxc.exe was not found at build time)")]
    ShaderUnavailable,
    #[error("capture command list is not open")]
    NoList,
    #[error("capture slot {slot} is outside 0..{CAPTURE_SLOTS}")]
    Slot { slot: usize },
    #[error("capture size {w}x{h} is zero")]
    ZeroSize { w: u32, h: u32 },
    #[error("invalid 98-float camera block: {reason}")]
    Camera { reason: String },
    #[error("capture D3D12 {call} failed: HRESULT 0x{hr:08X}")]
    D3d12 { call: &'static str, hr: i32 },
    #[error("capture resource: {0}")]
    Resource(String),
}

impl From<redstone_gpu::ResourceError> for CaptureError {
    fn from(error: redstone_gpu::ResourceError) -> Self {
        Self::Resource(error.to_string())
    }
}

struct CapturePipeline {
    root: ID3D12RootSignature,
    state: ID3D12PipelineState,
    heap: ID3D12DescriptorHeap,
    increment: u32,
}

struct CaptureSlot {
    depth: Texture,
    mv: Texture,
    render: (u32, u32),
    out: (u32, u32),
    /// Actual D3D12 state of `depth`/`mv` after the last recorded capture.
    state: D3D12_RESOURCE_STATES,
}

/// The process-wide capture state (one per device/session).
pub struct FrameCapture {
    pipeline: Option<CapturePipeline>,
    pipeline_failed: bool,
    slots: [Option<CaptureSlot>; CAPTURE_SLOTS],
    frame_id: u64,
    active: bool,
    capture: Option<CapturedFrame>,
    has_prev: bool,
    prev_view_proj: [f32; 16],
    prev_inv_view_proj: [f32; 16],
    mv_reset: bool,
    synthetic_frames: u64,
    capture_frames: u64,
    last_summary: String,
    /// The shared per-frame camera-motion metric + per-stage reset policy
    /// (`gMotionLast` / `gMotionStage` / `gMotionStageCache` in `ngx_dlss_render.cpp`).
    motion: SharedMotionPulse,
}

impl Default for FrameCapture {
    fn default() -> Self {
        Self {
            pipeline: None,
            pipeline_failed: false,
            slots: [const { None }; CAPTURE_SLOTS],
            frame_id: 0,
            active: false,
            capture: None,
            has_prev: false,
            prev_view_proj: [0.0; 16],
            prev_inv_view_proj: [0.0; 16],
            mv_reset: true,
            synthetic_frames: 0,
            capture_frames: 0,
            last_summary: "(none)".to_owned(),
            motion: SharedMotionPulse::new(MotionPolicyConfig::from_env()),
        }
    }
}

impl FrameCapture {
    /// `dx12DlssBeginFrame`: bump the frame id and clear this frame's capture validity.
    pub fn begin_frame(&mut self, active: bool) {
        self.frame_id = self.frame_id.wrapping_add(1);
        self.active = active;
        self.capture = None;
        if !active {
            self.mv_reset = true;
        }
    }

    /// `dx12DlssReset`: time history is discontinuous; the next real capture starts `prev=cur`.
    pub fn reset(&mut self) {
        self.capture = None;
        self.mv_reset = true;
        self.has_prev = false;
        self.prev_view_proj = [0.0; 16];
        self.prev_inv_view_proj = [0.0; 16];
    }

    pub fn frame_id(&self) -> u64 {
        self.frame_id
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    pub fn summary(&self) -> &str {
        &self.last_summary
    }

    pub fn captured(&self, slot: usize, frame_id: u64) -> Option<CapturedView<'_>> {
        let capture = self.capture.as_ref()?;
        if capture.slot != slot || capture.frame_id != frame_id {
            return None;
        }
        let slot = self.slots.get(slot)?.as_ref()?;
        Some(CapturedView {
            depth: &slot.depth,
            mv: &slot.mv,
            frame: *capture,
        })
    }

    /// The capture stored for `frame_id`, regardless of which command-list slot recorded it.
    ///
    /// The W2 command context can rotate slots between the capture pass and the blit (the
    /// Java capture uses `Dx12Device.sharedEncoder()`, while the blit receives the render
    /// thread's encoder). The capture textures are valid for either slot, so the blit can use
    /// the frame's record instead of silently degrading to the depth-only fallback.
    pub fn captured_any(&self, frame_id: u64) -> Option<CapturedView<'_>> {
        let capture = self.capture.as_ref()?;
        if capture.frame_id != frame_id {
            return None;
        }
        let slot = self.slots.get(capture.slot)?.as_ref()?;
        Some(CapturedView {
            depth: &slot.depth,
            mv: &slot.mv,
            frame: *capture,
        })
    }

    /// Which slot/frame the current capture is stored under, for diagnostics.
    pub fn capture_location(&self) -> Option<(usize, u64)> {
        self.capture
            .as_ref()
            .map(|capture| (capture.slot, capture.frame_id))
    }

    /// `ngxDlssMotionTakeReset`: does this temporal stage drop its history this frame?
    ///
    /// The metric was computed from the matrices the MV shader used, so the answer describes the
    /// motion vectors this frame's consumers actually received. Each stage owns its own history,
    /// latch and cooldown; a repeated query in one frame returns the cached decision.
    pub fn take_motion_reset(&mut self, stage: MotionStage) -> bool {
        self.motion.take_reset(stage, self.frame_id)
    }

    /// The last shared motion estimate (stale if no capture ran this frame, like the frozen host).
    #[must_use]
    pub fn motion_estimate(&self) -> MotionEstimate {
        self.motion.estimate()
    }

    /// `ngxDlssSetMotionPolicy`: change the reset thresholds without clearing stage history.
    pub fn set_motion_policy(&mut self, config: MotionPolicyConfig) {
        self.motion.set_config(config);
    }

    /// Record the 8x8 capture pass into an already-open command list.
    ///
    /// `out` is the presentation size (`surface.width/height`); the render size comes from the
    /// depth texture's descriptor. The caller owns list begin/end, like the frozen
    /// `ngxDlssCaptureFrame` contract.
    ///
    /// `depth_before` controls who owns the game-depth transition:
    ///
    /// * `Some(state)` — this API owns it (the crate-level GPU probes): transition `state ->
    ///   NON_PIXEL` before the pass and back to `state` after it.
    /// * `None` — the **caller** already transitioned the depth through its command-context state
    ///   tracker (`redstone-native` does this): record no depth barrier here.
    ///
    /// The caller-owned form is what the game needs: the Java capture hook runs at `renderLevel`
    /// TAIL while the vanilla world pass can still be open, so the depth is `DEPTH_WRITE` at that
    /// point. A hard-coded `COMMON` barrier there was a debug-layer ERROR 527 every frame (and its
    /// `COMMON` restore made the world pass's own `DEPTH_WRITE -> COMMON` restore fail too). The
    /// shared frontend encoder is the capture's own `CommandContext`, so its tracker already has
    /// the exact state — no cross-context heuristic is needed.
    #[allow(clippy::too_many_arguments)]
    pub fn capture(
        &mut self,
        device: &Device,
        list: &ID3D12GraphicsCommandList,
        slot: usize,
        depth: &ID3D12Resource,
        out: (u32, u32),
        data: &[f32],
        depth_before: Option<D3D12_RESOURCE_STATES>,
    ) -> Result<(), CaptureError> {
        let camera = CameraCapture::parse(data)?;
        self.record(device, list, slot, depth, out, camera, false, depth_before)
    }

    /// Depth-only fallback: a real R32F depth copy plus **synthetic zero** motion vectors.
    ///
    /// `depth_before` has the same contract as [`Self::capture`].
    pub fn capture_depth_only(
        &mut self,
        device: &Device,
        list: &ID3D12GraphicsCommandList,
        slot: usize,
        depth: &ID3D12Resource,
        out: (u32, u32),
        depth_before: Option<D3D12_RESOURCE_STATES>,
    ) -> Result<(), CaptureError> {
        let desc = unsafe { depth.GetDesc() };
        let render = (desc.Width as u32, desc.Height);
        if render.0 == 0 || render.1 == 0 || out.0 == 0 || out.1 == 0 {
            return Err(CaptureError::ZeroSize {
                w: render.0.max(out.0),
                h: render.1.max(out.1),
            });
        }
        let aspect = render.0 as f32 / render.1 as f32;
        self.record(
            device,
            list,
            slot,
            depth,
            out,
            CameraCapture::depth_only(aspect),
            true,
            depth_before,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn record(
        &mut self,
        device: &Device,
        list: &ID3D12GraphicsCommandList,
        slot: usize,
        depth: &ID3D12Resource,
        out: (u32, u32),
        camera: CameraCapture,
        synthetic_mv: bool,
        depth_before: Option<D3D12_RESOURCE_STATES>,
    ) -> Result<(), CaptureError> {
        if slot >= CAPTURE_SLOTS {
            return Err(CaptureError::Slot { slot });
        }
        let depth_desc = unsafe { depth.GetDesc() };
        let render = (depth_desc.Width as u32, depth_desc.Height);
        if render.0 == 0 || render.1 == 0 || out.0 == 0 || out.1 == 0 {
            return Err(CaptureError::ZeroSize {
                w: render.0.max(out.0),
                h: render.1.max(out.1),
            });
        }

        // Shared motion metric (`updateMotionMetric`, ngx_dlss_render.cpp:761-777). The effective
        // `prevVP` must be the one the MV shader uses: `prev = cur` until history exists or right
        // after a reset (so a zero-MV first frame measures as zero motion). A synthetic capture
        // must never overwrite the estimate: its identity matrices would report "stationary" for
        // a fast camera, the one combination that must not look safe.
        if !synthetic_mv {
            let previous = if self.has_prev && !self.mv_reset {
                self.prev_view_proj
            } else {
                camera.view_proj
            };
            let inputs = MotionInputs {
                cur_view_proj: &camera.view_proj,
                prev_view_proj: &previous,
                inv_view_proj: &camera.inv_view_proj_jittered,
                camera_position: camera.camera_pos,
                render,
            };
            self.motion.observe(&inputs);
        }

        // Recreating capture textures under recorded work needs a queue idle, exactly like the
        // oracle's `ensureResources` (`ngx_dlss_render.cpp:555-558`). This only happens on resize.
        if self
            .slots
            .get(slot)
            .and_then(Option::as_ref)
            .is_none_or(|current| current.render != render || current.out != out)
        {
            device
                .wait_idle(Some(DEFAULT_WAIT_TIMEOUT))
                .map_err(|error| {
                    CaptureError::Resource(format!("device idle before resize: {error}"))
                })?;
            self.slots[slot] = Some(self.create_slot(device, render, out)?);
        }
        self.ensure_pipeline(device)?;
        let pipeline = self
            .pipeline
            .as_ref()
            .ok_or(CaptureError::ShaderUnavailable)?;
        let capture_slot = self.slots[slot]
            .as_ref()
            .ok_or(CaptureError::Slot { slot })?;

        // Game depth: the caller-owned form leaves the barrier to the caller's state tracker (the
        // game path); the standalone form brackets it here for the crate-level GPU probes.
        if let Some(depth_before) = depth_before {
            transition(
                list,
                depth,
                depth_before,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            );
        }

        let before = if capture_slot.state == D3D12_RESOURCE_STATE_UNORDERED_ACCESS {
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS
        } else {
            capture_slot.state
        };
        transition(
            list,
            capture_slot.depth.raw(),
            before,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        );
        transition(
            list,
            capture_slot.mv.raw(),
            before,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        );

        let srv_desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R32_FLOAT,
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: DEFAULT_COMPONENT_MAPPING,
            Anonymous: windows::Win32::Graphics::Direct3D12::D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV {
                    MostDetailedMip: 0,
                    MipLevels: 1,
                    ResourceMinLODClamp: 0.0,
                    PlaneSlice: 0,
                },
            },
        };
        let uav_depth = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R32_FLOAT,
            ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
            Anonymous: Default::default(),
        };
        let uav_mv = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R16G16_FLOAT,
            ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
            Anonymous: Default::default(),
        };
        let cpu = |index: u32| descriptor_cpu(pipeline, slot, index);
        let srv_gpu = descriptor_gpu(pipeline, slot, 0);
        let uav_gpu = descriptor_gpu(pipeline, slot, 1);
        unsafe {
            device.raw_device().CreateShaderResourceView(
                depth,
                Some(&srv_desc as *const D3D12_SHADER_RESOURCE_VIEW_DESC),
                cpu(0),
            );
            device.raw_device().CreateUnorderedAccessView(
                capture_slot.depth.raw(),
                None,
                Some(&uav_depth as *const D3D12_UNORDERED_ACCESS_VIEW_DESC),
                cpu(1),
            );
            device.raw_device().CreateUnorderedAccessView(
                capture_slot.mv.raw(),
                None,
                Some(&uav_mv as *const D3D12_UNORDERED_ACCESS_VIEW_DESC),
                cpu(2),
            );
            list.SetDescriptorHeaps(&[Some(pipeline.heap.clone())]);
            list.SetComputeRootSignature(&pipeline.root);
            list.SetPipelineState(&pipeline.state);
        }

        let use_prev = self.has_prev && !self.mv_reset;
        let mut constants = [0.0f32; 52];
        constants[..16].copy_from_slice(&camera.view_proj);
        constants[16..32].copy_from_slice(&camera.inv_view_proj_jittered);
        let prev = if use_prev {
            self.prev_view_proj
        } else {
            camera.view_proj
        };
        constants[32..48].copy_from_slice(&prev);
        constants[48] = render.0 as f32;
        constants[49] = render.1 as f32;
        unsafe {
            list.SetComputeRoot32BitConstants(0, 52, constants.as_ptr() as *const c_void, 0);
            list.SetComputeRootDescriptorTable(1, srv_gpu);
            list.SetComputeRootDescriptorTable(2, uav_gpu);
            list.Dispatch(render.0.div_ceil(8), render.1.div_ceil(8), 1);
        }

        // Capture outputs are SRVs for the upscaler; the game depth goes back to COMMON.
        let after = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
        uav_barrier(list, capture_slot.depth.raw());
        uav_barrier(list, capture_slot.mv.raw());
        transition(
            list,
            capture_slot.depth.raw(),
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            after,
        );
        transition(
            list,
            capture_slot.mv.raw(),
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            after,
        );
        if let Some(depth_before) = depth_before {
            transition(
                list,
                depth,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                depth_before,
            );
        }
        if let Some(capture_slot) = self.slots[slot].as_mut() {
            capture_slot.state = after;
        }

        let capture = CapturedFrame {
            slot,
            frame_id: self.frame_id,
            render,
            out,
            camera,
            synthetic_mv,
        };
        self.capture = Some(capture);
        self.last_summary = format!(
            "depth=REAL mv={} slot={slot} render={}x{} out={}x{}",
            if synthetic_mv { "SYNTHETIC" } else { "REAL" },
            render.0,
            render.1,
            out.0,
            out.1
        );

        if synthetic_mv {
            self.synthetic_frames = self.synthetic_frames.saturating_add(1);
            self.mv_reset = true;
            self.prev_view_proj = camera.view_proj;
            self.prev_inv_view_proj = camera.inv_view_proj;
            if self.synthetic_frames == 1 || self.synthetic_frames % 120 == 0 {
                evidence(format!(
                    "[dx12-capture] WARNING synthesised zero MV #{} ({render:?} {out:?}); \
                     temporal stages must not trust this frame",
                    self.synthetic_frames
                ));
            }
        } else {
            self.capture_frames = self.capture_frames.saturating_add(1);
            self.prev_view_proj = camera.view_proj;
            self.prev_inv_view_proj = camera.inv_view_proj;
            self.has_prev = true;
            self.mv_reset = false;
        }
        Ok(())
    }

    fn ensure_pipeline(&mut self, device: &Device) -> Result<(), CaptureError> {
        if self.pipeline.is_some() {
            return Ok(());
        }
        if self.pipeline_failed {
            return Err(CaptureError::ShaderUnavailable);
        }
        // The MV shader is a catalog-owned build-time artifact (`ShaderId::MvCs`); a build
        // without DXC has no artifact and the capture path degrades exactly as before.
        let Some(mv_cs) =
            redstone_shaders::find_shader_entry(redstone_shaders::ShaderId::MvCs, "main")
        else {
            self.pipeline_failed = true;
            evidence(
                "[dx12-capture] MV compute shader unavailable (redstone-shaders has no \
                 build-time MvCs artifact; built without dxc.exe or the catalog is stale); \
                 FSR4 capture falls back to the bilinear path",
            );
            return Err(CaptureError::ShaderUnavailable);
        };
        let mv_cs = mv_cs.bytes;
        let root = create_root_signature(device)?;
        let state = unsafe {
            device
                .raw_device()
                .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: ManuallyDrop::new(Some(root.clone())),
                    CS: windows::Win32::Graphics::Direct3D12::D3D12_SHADER_BYTECODE {
                        pShaderBytecode: mv_cs.as_ptr().cast(),
                        BytecodeLength: mv_cs.len(),
                    },
                    ..Default::default()
                })
        }
        .map_err(|error| CaptureError::D3d12 {
            call: "CreateComputePipelineState(mv_cs)",
            hr: error.code().0,
        })?;
        let heap = unsafe {
            device
                .raw_device()
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: (CAPTURE_SLOTS * 3) as u32,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
        }
        .map_err(|error| CaptureError::D3d12 {
            call: "CreateDescriptorHeap(mv_cs)",
            hr: error.code().0,
        })?;
        let increment = unsafe {
            device
                .raw_device()
                .GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)
        };
        self.pipeline = Some(CapturePipeline {
            root,
            state,
            heap,
            increment,
        });
        evidence(format!(
            "[dx12-capture] MV compute pipeline ready: shader=mv_cs DXIL={} B \
             rootSig=b0/t0/u0,u1 constants=52D groups=8x8 slots={CAPTURE_SLOTS}",
            mv_cs.len()
        ));
        Ok(())
    }

    fn create_slot(
        &self,
        device: &Device,
        render: (u32, u32),
        out: (u32, u32),
    ) -> Result<CaptureSlot, CaptureError> {
        let usage = TextureUsage::NONE.with(TextureUsage::TEXTURE_BINDING | TextureUsage::UAV);
        let depth_desc =
            TextureDescription::texture_2d(GpuFormat::try_new(R32F_ORDINAL)?, render.0, render.1)?
                .with_usage(usage)?;
        let mv_desc = TextureDescription::texture_2d(
            GpuFormat::try_new(R16G16F_ORDINAL)?,
            render.0,
            render.1,
        )?
        .with_usage(usage)?;
        Ok(CaptureSlot {
            depth: Texture::create(device, &depth_desc)?,
            mv: Texture::create(device, &mv_desc)?,
            render,
            out,
            state: D3D12_RESOURCE_STATE_COMMON,
        })
    }
}

fn descriptor_cpu(
    pipeline: &CapturePipeline,
    slot: usize,
    index: u32,
) -> D3D12_CPU_DESCRIPTOR_HANDLE {
    let base = unsafe { pipeline.heap.GetCPUDescriptorHandleForHeapStart() };
    D3D12_CPU_DESCRIPTOR_HANDLE {
        ptr: base.ptr + (slot * 3 + index as usize) * pipeline.increment as usize,
    }
}

fn descriptor_gpu(
    pipeline: &CapturePipeline,
    slot: usize,
    index: usize,
) -> D3D12_GPU_DESCRIPTOR_HANDLE {
    let base = unsafe { pipeline.heap.GetGPUDescriptorHandleForHeapStart() };
    D3D12_GPU_DESCRIPTOR_HANDLE {
        ptr: base.ptr + (slot * 3 + index) as u64 * pipeline.increment as u64,
    }
}

fn create_root_signature(device: &Device) -> Result<ID3D12RootSignature, CaptureError> {
    let srv_range = D3D12_DESCRIPTOR_RANGE {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
        NumDescriptors: 1,
        BaseShaderRegister: 0,
        RegisterSpace: 0,
        OffsetInDescriptorsFromTableStart: 0,
    };
    let uav_range = D3D12_DESCRIPTOR_RANGE {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
        NumDescriptors: 2,
        BaseShaderRegister: 0,
        RegisterSpace: 0,
        OffsetInDescriptorsFromTableStart: 0,
    };
    let parameters = [
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                Constants: D3D12_ROOT_CONSTANTS {
                    ShaderRegister: 0,
                    RegisterSpace: 0,
                    Num32BitValues: 52,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                    NumDescriptorRanges: 1,
                    pDescriptorRanges: &srv_range,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                    NumDescriptorRanges: 1,
                    pDescriptorRanges: &uav_range,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
    ];
    let desc = D3D12_ROOT_SIGNATURE_DESC {
        NumParameters: 3,
        pParameters: parameters.as_ptr(),
        NumStaticSamplers: 0,
        pStaticSamplers: ptr::null(),
        Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
    };
    let mut blob: Option<ID3DBlob> = None;
    let mut error: Option<ID3DBlob> = None;
    unsafe {
        D3D12SerializeRootSignature(
            &desc,
            D3D_ROOT_SIGNATURE_VERSION_1,
            &mut blob,
            Some(&mut error),
        )
    }
    .map_err(|error| CaptureError::D3d12 {
        call: "D3D12SerializeRootSignature(mv_cs)",
        hr: error.code().0,
    })?;
    let blob = blob.ok_or_else(|| CaptureError::Resource("root signature blob is null".into()))?;
    let bytes = unsafe {
        std::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize())
    };
    unsafe { device.raw_device().CreateRootSignature(0, bytes) }.map_err(|error| {
        CaptureError::D3d12 {
            call: "CreateRootSignature(mv_cs)",
            hr: error.code().0,
        }
    })
}

struct OwnedBarrier {
    barrier: D3D12_RESOURCE_BARRIER,
}

impl OwnedBarrier {
    fn transition(
        resource: &ID3D12Resource,
        before: D3D12_RESOURCE_STATES,
        after: D3D12_RESOURCE_STATES,
    ) -> Self {
        Self {
            barrier: D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                        pResource: ManuallyDrop::new(Some(resource.clone())),
                        Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                        StateBefore: before,
                        StateAfter: after,
                    }),
                },
            },
        }
    }

    fn uav(resource: &ID3D12Resource) -> Self {
        Self {
            barrier: D3D12_RESOURCE_BARRIER {
                Type: windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_BARRIER_TYPE_UAV,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    UAV: ManuallyDrop::new(
                        windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_UAV_BARRIER {
                            pResource: ManuallyDrop::new(Some(resource.clone())),
                        },
                    ),
                },
            },
        }
    }
}

impl Drop for OwnedBarrier {
    fn drop(&mut self) {
        // SAFETY: the transition variant is the only one constructed here; it owns one AddRef.
        unsafe {
            if self.barrier.Type
                == windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_BARRIER_TYPE_UAV
            {
                let uav = ManuallyDrop::into_inner(ptr::read(&self.barrier.Anonymous.UAV));
                drop(ManuallyDrop::into_inner(uav.pResource));
            } else {
                let transition =
                    ManuallyDrop::into_inner(ptr::read(&self.barrier.Anonymous.Transition));
                drop(ManuallyDrop::into_inner(transition.pResource));
            }
        }
    }
}

fn transition(
    list: &ID3D12GraphicsCommandList,
    resource: &ID3D12Resource,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
) {
    if before == after {
        return;
    }
    let barrier = OwnedBarrier::transition(resource, before, after);
    // SAFETY: the caller's list is open; the barrier owns its reference until after the call.
    unsafe { list.ResourceBarrier(std::slice::from_ref(&barrier.barrier)) };
}

fn uav_barrier(list: &ID3D12GraphicsCommandList, resource: &ID3D12Resource) {
    let barrier = OwnedBarrier::uav(resource);
    // SAFETY: the caller's list is open; the barrier owns its reference until after the call.
    unsafe { list.ResourceBarrier(std::slice::from_ref(&barrier.barrier)) };
}

// Keep the readback constants used by the probe/test helper in one place.
pub const CAPTURE_FLOAT_COUNT: usize = FLOATS;
pub const CAPTURE_COPY_STATES: (D3D12_RESOURCE_STATES, D3D12_RESOURCE_STATES) = (
    D3D12_RESOURCE_STATE_COPY_SOURCE,
    D3D12_RESOURCE_STATE_COPY_DEST,
);

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_block() -> Vec<f32> {
        let mut data = vec![0.0f32; CAPTURE_FLOAT_COUNT];
        let identity = [
            1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
        ];
        for block in 0..5 {
            data[block * 16..block * 16 + 16].copy_from_slice(&identity);
        }
        data[92] = 0.05;
        data[93] = 1024.0;
        data[94] = 1.221_730_5;
        data[95] = 16.0 / 9.0;
        data
    }

    #[test]
    fn the_camera_contract_matches_the_98_float_layout() {
        let camera = CameraCapture::parse(&valid_block()).expect("valid block");
        assert_eq!(camera.view_proj[0], 1.0);
        assert_eq!(camera.near, 0.05);
        assert_eq!(camera.far, 1024.0);
        assert!((camera.aspect - 16.0 / 9.0).abs() < 1e-6);
        assert_eq!(camera.jitter, (0.0, 0.0));
    }

    #[test]
    fn an_invalid_camera_block_is_rejected_not_forwarded() {
        assert!(CameraCapture::parse(&[0.0; 97]).is_err());
        let mut nan = valid_block();
        nan[0] = f32::NAN;
        assert!(CameraCapture::parse(&nan).is_err());
        let mut inverted = valid_block();
        inverted[93] = 0.01;
        assert!(CameraCapture::parse(&inverted).is_err());
        let mut fov = valid_block();
        fov[94] = 4.0;
        assert!(CameraCapture::parse(&fov).is_err());
        let mut aspect = valid_block();
        aspect[95] = 0.0;
        assert!(CameraCapture::parse(&aspect).is_err());
    }

    #[test]
    fn the_depth_only_fallback_uses_identity_matrices_and_zero_jitter() {
        let camera = CameraCapture::depth_only(16.0 / 9.0);
        assert_eq!(camera.view_proj, camera.inv_view_proj_jittered);
        assert_eq!(camera.view_proj[0], 1.0);
        assert_eq!(camera.jitter, (0.0, 0.0));
        assert_eq!(camera.far, 1024.0);
    }

    #[test]
    fn begin_frame_advances_and_clears_the_capture() {
        let mut capture = FrameCapture::default();
        capture.begin_frame(true);
        assert_eq!(capture.frame_id(), 1);
        assert!(capture.is_active());
        assert!(capture.captured(0, 1).is_none());
        capture.begin_frame(false);
        assert_eq!(capture.frame_id(), 2);
        assert!(!capture.is_active());
        assert!(capture.captured(0, 2).is_none());
    }

    #[test]
    fn reset_invalidates_the_previous_matrix_without_forgetting_the_frame_id() {
        let mut capture = FrameCapture::default();
        capture.begin_frame(true);
        capture.has_prev = true;
        capture.mv_reset = false;
        capture.reset();
        assert!(capture.mv_reset);
        assert!(!capture.has_prev);
        assert_eq!(capture.frame_id(), 1);
    }

    #[test]
    fn the_shared_motion_pulse_starts_closed_and_is_per_frame() {
        let mut capture = FrameCapture::default();
        capture.set_motion_policy(crate::motion::MotionPolicyConfig::default());
        // No capture has run yet: the pulse must never invent a reset (`gMotionHaveFrame == false`).
        assert!(!capture.take_motion_reset(MotionStage::Nrc));
        assert!(!capture.motion_estimate().valid);
        // The estimate is only written by a real capture; the synthetic depth-only path keeps the
        // last real metric (its identity matrices must not look stationary).
        capture.begin_frame(true);
        assert_eq!(capture.frame_id(), 1);
        assert!(!capture.take_motion_reset(MotionStage::Nrc));
    }
}
