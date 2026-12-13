//! W4.8 hand denoiser: two compute passes (spatial cross-bilateral → UAV barrier → temporal
//! reprojection with the 3x3 TAA clamp), the 7-descriptor named table, the 48-DWORD constants
//! block and the history parity/reset rules.
//!
//! Contract, ported from `native/src/rt_hand_denoise.cpp`:
//!
//! * **One 7-descriptor table, named slots.** Slots 0-4 are SRVs, 5-6 UAVs. The port binds a
//!   5-SRV table at offset 0 and a 2-UAV table at its own offset 0, so a UAV can never alias an
//!   SRV slot (the oracle's `kUavInTable = 5` arithmetic is the hazard this removes).
//! * **48 root-constant DWORDs.** `InvVP` (16) + `PrevVP` (16) + `CameraPos` (4) + `Size` (4) +
//!   `Filter` (4) + `Temporal` (4). `PrevVP` replaces the unused `CurVP` slot: temporal
//!   reprojection needs the previous frame's world→clip transform, and the current pixel's NDC is
//!   already known. The W4.8 ABI carries no motion-vector texture, so the shader derives
//!   camera-only motion from the raw reversed-Z depth and these two matrices.
//! * **Two passes, one list**: spatial cross-bilateral (A) → explicit texture UAV barrier →
//!   temporal reprojection (B) → UAV→SRV transitions. Pass B reads A's result as `t0`; the two
//!   history textures are swapped by parity and reset on the first frame, a resize, a config change
//!   or an explicit reset.
//! * **Guide fallback**: `Filter.w` selects what is actually available — 0 = no guides (uniform
//!   spatial Gaussian), 1 = raw depth only, 2 = raw depth + G-buffer octahedral normals (the
//!   shipped path), 3 = G-buffer linear depth + normals (no reprojection). The guide must be this
//!   frame's, never last frame's.
//!
//! Output: the caller owns the Java `R16_FLOAT` target (`dx12RtHandDenoiseDispatch`'s `outHand`),
//! so the temporal pass writes single-channel R16F UAVs; the spatial pass's RGBA16F target keeps
//! the guide channels for the temporal pass.

#![allow(unsafe_code)] // the texture UAV barrier records a raw D3D12 barrier.

use redstone_diag::{counter, evidence};
use redstone_gpu::Device;
use redstone_gpu::GpuFormat;
use redstone_gpu::cmd::CommandContext;
use redstone_gpu::contracts::BufferDescription;
use redstone_gpu::descriptor::DescriptorWriter;
use redstone_gpu::resource::{
    Buffer, BufferUsage, MapAccess, ResourceUse, SrvViewDescription, Texture, TextureDescription,
    TextureUsage, UavViewDescription,
};
use redstone_shaders::ShaderId;

use crate::compute::{self, ComputePipeline};
use crate::dxr::DxrError;
use crate::gbuffer::{CameraBlock, f32_to_half};
use crate::stats::{R16F_ORDINAL, RGBA16F_ORDINAL};

/// SRVs in the hand-denoiser table.
pub const SRV_COUNT: u32 = 5;

/// UAVs in the table.
pub const UAV_COUNT: u32 = 2;

/// Root-constant DWORDs.
pub const CONSTANT_DWORDS: usize = 48;

/// History textures (read/write pair; parity selects which is which).
pub const HISTORY_TEXTURES: usize = 2;

/// Default strength (`rt_hand_denoise_strength = 60`).
pub const DEFAULT_STRENGTH: f32 = 0.60;

/// Minimum strength at which the pass uses 5x5 taps (the oracle's `0.70`).
pub const FIVE_TAP_STRENGTH: f32 = 0.70;

/// Named SRV slots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandSrv {
    /// Pass A: raw visibility RGBA16F. Pass B: the spatial result.
    Visibility = 0,
    /// Scene depth R32F (raw reversed-Z, or the G-buffer linear depth in mode 3).
    Depth = 1,
    /// G-buffer normals RGBA16F (fallback: raw depth / dummy).
    Guide = 2,
    /// Motion stand-in (unused; motion is derived from depth and matrices).
    Motion = 3,
    /// Pass B history R16F (unused in pass A).
    History = 4,
}

/// Named UAV slots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandUav {
    /// Pass A: spatial result RGBA16F. Pass B: the final output R16F.
    Output = 0,
    /// Pass A: the Java output stand-in RGBA16F. Pass B: the history write R16F.
    HistoryOut = 1,
}

/// The 48-DWORD constants block, in the shader's register order.
#[derive(Debug, Clone, Copy)]
pub struct HandConstants {
    /// 48 words in the shader's order.
    pub words: [u32; CONSTANT_DWORDS],
}

impl Default for HandConstants {
    fn default() -> Self {
        Self::zeroed()
    }
}

impl HandConstants {
    /// All zero.
    pub const fn zeroed() -> Self {
        Self {
            words: [0; CONSTANT_DWORDS],
        }
    }

    /// `InvVP` at words 0..15 and `PrevVP` at 16..31.
    pub fn set_matrices(&mut self, inv_view_proj: &[f32; 16], prev_view_proj: &[f32; 16]) {
        for (index, value) in inv_view_proj.iter().enumerate() {
            self.words[index] = value.to_bits();
        }
        for (index, value) in prev_view_proj.iter().enumerate() {
            self.words[16 + index] = value.to_bits();
        }
    }

    /// `CameraPos.xyz` at 32..34 (`w = 1`).
    pub fn set_camera_position(&mut self, position: [f32; 3]) {
        for (index, value) in position.iter().enumerate() {
            self.words[32 + index] = value.to_bits();
        }
        self.words[35] = 1.0f32.to_bits();
    }

    /// `Size = (w, h, 1/w, 1/h)` at words 36..39.
    pub fn set_size(&mut self, width: u32, height: u32) {
        let w = width.max(1) as f32;
        let h = height.max(1) as f32;
        for (index, value) in [w, h, 1.0 / w, 1.0 / h].into_iter().enumerate() {
            self.words[36 + index] = value.to_bits();
        }
    }

    /// `Filter = (radius, sigma, depth tolerance, guide mode)` at words 40..43.
    pub fn set_filter(&mut self, radius: f32, sigma: f32, depth_tolerance: f32, guide_mode: u32) {
        for (index, value) in [radius, sigma, depth_tolerance, guide_mode as f32]
            .into_iter()
            .enumerate()
        {
            self.words[40 + index] = value.to_bits();
        }
    }

    /// `Temporal = (blend, reset, motion threshold px, parity)` at words 44..47.
    ///
    /// All four words are IEEE-754 binary32: the HLSL declares `float4 Temporal` and tests
    /// `Temporal.y > 0.5`, so a raw integer `1` would read back as a subnormal and never reset.
    pub fn set_temporal(&mut self, blend: f32, reset: bool, motion_threshold: f32, parity: u32) {
        self.words[44] = blend.to_bits();
        self.words[45] = (u8::from(reset) as f32).to_bits();
        self.words[46] = motion_threshold.to_bits();
        self.words[47] = (parity as f32).to_bits();
    }
}

/// Strength mapping (the oracle's `RtHandDenoiseConfig::strength` derive).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HandConfig {
    /// Mirrors `Dx12Config.isRtHandDenoiseActive()` (`rt_shadows=1 AND rt_hand_denoise=1`).
    pub enabled: bool,
    /// 0..1: drives both the spatial tap radius and the maximum history weight.
    pub strength: f32,
}

impl Default for HandConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            strength: DEFAULT_STRENGTH,
        }
    }
}

impl HandConfig {
    /// `radius = 2` (5x5) above 0.70, otherwise `1` (3x3).
    pub fn radius(&self) -> u32 {
        if self.strength >= FIVE_TAP_STRENGTH {
            2
        } else {
            1
        }
    }

    /// `historyMaxWeight = clamp(0.50 + 0.45 * strength, 0, 0.95)`.
    pub fn history_weight(&self) -> f32 {
        (0.50 + 0.45 * self.strength.clamp(0.0, 1.0)).clamp(0.0, 0.95)
    }

    /// `3x3`/`5x5` label for the evidence line.
    pub fn taps(&self) -> &'static str {
        if self.radius() == 2 { "5x5" } else { "3x3" }
    }
}

/// The history/parity state of one denoiser instance.
#[derive(Debug, Default)]
pub struct HandHistory {
    read: usize,
    frames: u64,
    resets: u64,
}

impl HandHistory {
    /// Read index (0/1).
    pub const fn read(&self) -> usize {
        self.read
    }

    /// Write index (the other texture).
    pub const fn write(&self) -> usize {
        1 - self.read
    }

    /// Frames dispatched.
    pub const fn frames(&self) -> u64 {
        self.frames
    }

    /// Manual/first-frame resets.
    pub const fn resets(&self) -> u64 {
        self.resets
    }

    /// Should the next dispatch reset the history (first frame)?
    pub const fn needs_reset(&self) -> bool {
        self.frames == 0
    }

    /// Advance the parity after a dispatch; `reset` counts the reset.
    pub fn advance(&mut self, reset: bool) {
        self.read = self.write();
        self.frames += 1;
        if reset {
            self.resets += 1;
        }
    }

    /// Force a reset on the next dispatch (manual reset / resize / config change).
    pub fn request_reset(&mut self) {
        self.frames = 0;
        self.resets += 1;
    }
}

/// The per-frame camera subset the filter needs, parsed from the Java 86-float block.
#[derive(Debug, Clone, Copy)]
pub struct HandCamera {
    /// Clip -> world (current frame).
    pub inv_view_proj: [f32; 16],
    /// World -> clip (current frame).
    pub view_proj: [f32; 16],
    /// World -> clip (previous frame).
    pub prev_view_proj: [f32; 16],
    /// Camera world position.
    pub position: [f32; 3],
}

impl HandCamera {
    /// Take the layout `Dx12RtShadowDriver.buildCameraBlock` writes (see [`CameraBlock`]).
    pub fn from_block(block: &CameraBlock) -> Self {
        Self {
            inv_view_proj: block.inv_view_proj,
            view_proj: block.view_proj,
            prev_view_proj: block.prev_view_proj,
            position: block.position,
        }
    }
}

/// What guides the dispatch actually found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuideMode {
    /// No depth: constant dummy depth + uniform spatial Gaussian, no reprojection.
    None,
    /// Raw reversed-Z depth only.
    RawDepth,
    /// Raw reversed-Z depth + this frame's G-buffer octahedral normals (the shipped path).
    RawDepthNormals,
    /// G-buffer linear depth + normals (no raw depth, so no reprojection).
    LinearDepthNormals,
}

impl GuideMode {
    /// The shader's `Filter.w` value.
    pub const fn value(self) -> u32 {
        match self {
            Self::None => 0,
            Self::RawDepth => 1,
            Self::RawDepthNormals => 2,
            Self::LinearDepthNormals => 3,
        }
    }

    /// The depth tolerance (`Filter.z`) in the depth space the guide uses.
    pub const fn depth_tolerance(self) -> f32 {
        match self {
            Self::None => 1.0,
            Self::RawDepth | Self::RawDepthNormals => 0.02,
            Self::LinearDepthNormals => 1.0,
        }
    }

    /// Whether the raw reversed-Z depth is available for reprojection.
    pub const fn can_reproject(self) -> bool {
        matches!(self, Self::RawDepth | Self::RawDepthNormals)
    }

    /// The evidence-line label.
    pub const fn label(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::RawDepth => "raw-depth",
            Self::RawDepthNormals => "raw-depth+normals",
            Self::LinearDepthNormals => "linear-depth+normals",
        }
    }
}

/// The internal render targets of one denoiser size.
#[derive(Debug)]
struct HandTextures {
    width: u32,
    height: u32,
    spatial: Texture,
    history: [Texture; HISTORY_TEXTURES],
    /// 1.0 R32F: keeps the spatial depth test uniform when no depth exists.
    dummy_depth: Texture,
    /// RGBA16F zero used as an SRV stand-in (unused motion/history slots).
    dummy_rgba_srv: Texture,
    /// RGBA16F zero used as pass A's unused `u1`.
    dummy_rgba_uav: Texture,
    sources: Vec<Buffer>,
    initialized: bool,
}

/// The W4.8 runtime: two pipelines, the internal targets, history state and evidence.
#[derive(Debug, Default)]
pub struct HandDenoiseRuntime {
    config: HandConfig,
    spatial_pipeline: Option<ComputePipeline>,
    temporal_pipeline: Option<ComputePipeline>,
    textures: Option<HandTextures>,
    history: HandHistory,
    frames: u64,
    last_width: u32,
    last_height: u32,
    last_radius: u32,
    last_blend: f32,
    /// The previous dispatch's world->clip matrix.
    ///
    /// The Java driver calls `buildCameraBlock` more than once per frame (the G-buffer and the
    /// hand stage each call it), and that helper advances its own `prevViewProj` on every call —
    /// so the block the hand stage receives has `prevViewProj == viewProj` for the *same* frame.
    /// The runtime therefore keeps the previous dispatch's matrix itself; the block's prev slot is
    /// only the fallback for the first frame.
    last_view_proj: Option<[f32; 16]>,
    force_reset: bool,
    status: String,
}

impl HandDenoiseRuntime {
    /// A disabled runtime with the default strength.
    pub fn new() -> Self {
        Self {
            config: HandConfig::default(),
            status: "hand denoise: idle".to_owned(),
            ..Self::default()
        }
    }

    /// `dx12RtHandDenoiseConfigure`: enabled + strength 0..100 mapped to 0..1.
    pub fn configure(&mut self, enabled: bool, strength_percent: i32) {
        let strength = (f32::from(strength_percent as i16).clamp(0.0, 100.0)) / 100.0;
        let next = HandConfig { enabled, strength };
        if next == self.config {
            return;
        }
        self.config = next;
        self.force_reset = true;
        self.status = format!(
            "hand denoise: {} strength={:.2}",
            if enabled { "enabled" } else { "disabled" },
            self.config.strength
        );
        evidence(format!(
            "hand denoise config: enabled={} strength={:.2} radius={} ({}) blend={:.2}",
            u8::from(enabled),
            self.config.strength,
            self.config.radius(),
            self.config.taps(),
            self.config.history_weight(),
        ));
    }

    /// The config currently applied.
    pub const fn config(&self) -> &HandConfig {
        &self.config
    }

    /// Whether the pass is enabled.
    pub const fn enabled(&self) -> bool {
        self.config.enabled
    }

    /// Dispatches recorded since creation.
    pub const fn frames(&self) -> u64 {
        self.frames
    }

    /// History parity state.
    pub const fn history(&self) -> &HandHistory {
        &self.history
    }

    /// The spatial target of the last dispatch (diagnostics / the GPU probe).
    pub fn spatial_texture(&self) -> Option<&Texture> {
        self.textures.as_ref().map(|textures| &textures.spatial)
    }

    /// The read/write history textures of the last dispatch.
    pub fn history_texture(&self, index: usize) -> Option<&Texture> {
        self.textures
            .as_ref()
            .and_then(|textures| textures.history.get(index))
    }

    /// One-line state for `dx12RtHandDenoiseStatus`.
    pub fn status_line(&self) -> String {
        format!(
            "hand denoise enabled={} strength={:.2} radius={} ({}) blend={:.2} frames={} \
             resets={} size={}x{} | {}",
            u8::from(self.config.enabled),
            self.config.strength,
            self.config.radius(),
            self.config.taps(),
            self.config.history_weight(),
            self.history.frames(),
            self.history.resets(),
            self.last_width,
            self.last_height,
            self.status,
        )
    }

    /// Record the two-pass denoise on the caller's open list.
    ///
    /// `raw_depth` is the scene depth in reversed-Z (`D32F`/`R32F`); `linear_depth` and `normals`
    /// are this frame's G-buffer guides when available. At least one depth source is needed for
    /// edge-preservation; without one the pass degrades to a uniform spatial Gaussian and says so
    /// in the evidence line.
    #[allow(clippy::too_many_arguments)]
    pub fn dispatch(
        &mut self,
        device: &Device,
        context: &mut CommandContext,
        visibility: &Texture,
        output: &Texture,
        raw_depth: Option<&Texture>,
        linear_depth: Option<&Texture>,
        normals: Option<&Texture>,
        camera: &HandCamera,
        width: u32,
        height: u32,
    ) -> Result<(), DxrError> {
        if !self.config.enabled {
            return Err(DxrError::ComputeDispatch {
                reason: "rt_hand_denoise disabled".to_owned(),
            });
        }
        if !context.is_open() {
            return Err(DxrError::ComputeDispatch {
                reason: "no open command list".to_owned(),
            });
        }
        if width == 0 || height == 0 {
            return Err(DxrError::ComputeDispatch {
                reason: format!("zero dispatch size {width}x{height}"),
            });
        }
        if visibility.description().format().ordinal() != RGBA16F_ORDINAL {
            return Err(DxrError::ComputeDispatch {
                reason: format!(
                    "visibility mask must be RGBA16F (ordinal {RGBA16F_ORDINAL}, got {})",
                    visibility.description().format().ordinal()
                ),
            });
        }
        if output.description().format().ordinal() != R16F_ORDINAL {
            return Err(DxrError::ComputeDispatch {
                reason: format!(
                    "hand output must be R16F (ordinal {R16F_ORDINAL}, got {})",
                    output.description().format().ordinal()
                ),
            });
        }
        if !output.usage().uav() {
            return Err(DxrError::ComputeDispatch {
                reason: "hand output has no UAV usage".to_owned(),
            });
        }
        if visibility.width() != width || visibility.height() != height {
            return Err(DxrError::ComputeDispatch {
                reason: format!(
                    "visibility is {}x{} but the dispatch is {width}x{height}",
                    visibility.width(),
                    visibility.height()
                ),
            });
        }
        if output.width() != width || output.height() != height {
            return Err(DxrError::ComputeDispatch {
                reason: format!(
                    "hand output is {}x{} but the dispatch is {width}x{height}",
                    output.width(),
                    output.height()
                ),
            });
        }
        for (what, texture) in [
            ("raw depth", raw_depth),
            ("linear depth", linear_depth),
            ("normals", normals),
        ] {
            if let Some(texture) = texture {
                if texture.width() != width || texture.height() != height {
                    return Err(DxrError::ComputeDispatch {
                        reason: format!(
                            "{what} guide is {}x{} but the dispatch is {width}x{height}",
                            texture.width(),
                            texture.height()
                        ),
                    });
                }
            }
        }
        self.ensure_pipelines(device)?;
        self.ensure_textures(device, context, width, height)?;

        let mode = match (raw_depth, linear_depth, normals) {
            (Some(_), _, Some(_)) => GuideMode::RawDepthNormals,
            (Some(_), _, None) => GuideMode::RawDepth,
            (None, Some(_), Some(_)) => GuideMode::LinearDepthNormals,
            _ => GuideMode::None,
        };
        let depth_guide = match mode {
            GuideMode::RawDepth | GuideMode::RawDepthNormals => raw_depth,
            GuideMode::LinearDepthNormals => linear_depth,
            GuideMode::None => None,
        };
        let size_changed = self.last_width != width || self.last_height != height;
        let config_changed = self.last_radius != self.config.radius()
            || (self.last_blend - self.config.history_weight()).abs() > 1e-6;
        let reset =
            self.force_reset || self.history.needs_reset() || size_changed || config_changed;
        self.force_reset = false;
        self.last_width = width;
        self.last_height = height;
        self.last_radius = self.config.radius();
        self.last_blend = self.config.history_weight();
        let parity = self.history.read() as u32;
        let read = self.history.read();
        let write = self.history.write();

        let spatial_pipeline = self.spatial_pipeline.as_ref().expect("ensured above");
        let temporal_pipeline = self.temporal_pipeline.as_ref().expect("ensured above");
        let textures = self.textures.as_ref().expect("ensured above");
        let set = compute::compute_set(context);
        let prev_view_proj = self.last_view_proj.unwrap_or(camera.prev_view_proj);
        let mut constants = HandConstants::zeroed();
        constants.set_matrices(&camera.inv_view_proj, &prev_view_proj);
        constants.set_camera_position(camera.position);
        constants.set_size(width, height);
        constants.set_filter(
            self.config.radius() as f32,
            0.12,
            mode.depth_tolerance(),
            mode.value(),
        );
        constants.set_temporal(self.config.history_weight(), reset, 96.0, parity);

        // --- pass A: spatial cross-bilateral -------------------------------------------------
        {
            let writer = DescriptorWriter::new(device, spatial_pipeline.heap());
            let depth_texture = depth_guide.unwrap_or(&textures.dummy_depth);
            // Modes 2 and 3 both carry the octahedral normal guide (raw or linear depth).
            let guide_texture = if mode.value() >= 2 {
                normals.unwrap_or(&textures.dummy_rgba_srv)
            } else {
                &textures.dummy_rgba_srv
            };
            let srvs: [&Texture; SRV_COUNT as usize] = [
                visibility,
                depth_texture,
                guide_texture,
                &textures.dummy_rgba_srv,
                &textures.dummy_rgba_srv,
            ];
            for (index, texture) in srvs.iter().enumerate() {
                let view = SrvViewDescription::for_texture(texture.description(), 0, 1)?;
                writer.write_texture_srv(
                    spatial_pipeline.srv_slot(set, index as u32),
                    texture,
                    &view,
                )?;
            }
            let uavs = [&textures.spatial, &textures.dummy_rgba_uav];
            for (index, texture) in uavs.iter().enumerate() {
                let view = UavViewDescription::for_texture(texture.description(), 0)?;
                writer.write_texture_uav(
                    spatial_pipeline.uav_slot(set, index as u32),
                    texture,
                    &view,
                )?;
            }
        }
        for texture in [
            Some(visibility),
            depth_guide,
            if mode.value() == 2 || mode.value() == 3 {
                normals
            } else {
                None
            },
        ]
        .into_iter()
        .flatten()
        {
            context.transition_texture(texture, ResourceUse::ShaderRead)?;
        }
        for texture in [&textures.dummy_rgba_srv, &textures.dummy_depth] {
            context.transition_texture(texture, ResourceUse::ShaderRead)?;
        }
        context.transition_texture(&textures.spatial, ResourceUse::UnorderedAccess)?;
        context.transition_texture(&textures.dummy_rgba_uav, ResourceUse::UnorderedAccess)?;
        compute::dispatch(
            context,
            spatial_pipeline,
            set,
            &constants.words,
            width,
            height,
        )?;
        // Explicit UAV barrier before pass B reads the spatial result as an SRV (the oracle's
        // `kSpatialBarrier`); the descriptor transition below is also a full barrier.
        compute::uav_barrier_texture(context, &textures.spatial)?;
        context.transition_texture(&textures.spatial, ResourceUse::ShaderRead)?;

        // --- pass B: temporal reprojection + TAA clamp ---------------------------------------
        {
            let writer = DescriptorWriter::new(device, temporal_pipeline.heap());
            let srvs: [&Texture; SRV_COUNT as usize] = [
                &textures.spatial,
                depth_guide.unwrap_or(&textures.dummy_depth),
                &textures.dummy_rgba_srv,
                &textures.history[read],
                &textures.dummy_depth,
            ];
            for (index, texture) in srvs.iter().enumerate() {
                let view = SrvViewDescription::for_texture(texture.description(), 0, 1)?;
                writer.write_texture_srv(
                    temporal_pipeline.srv_slot(set, index as u32),
                    texture,
                    &view,
                )?;
            }
            let uavs = [output, &textures.history[write]];
            for (index, texture) in uavs.iter().enumerate() {
                let view = UavViewDescription::for_texture(texture.description(), 0)?;
                writer.write_texture_uav(
                    temporal_pipeline.uav_slot(set, index as u32),
                    texture,
                    &view,
                )?;
            }
        }
        context.transition_texture(&textures.history[read], ResourceUse::ShaderRead)?;
        context.transition_texture(output, ResourceUse::UnorderedAccess)?;
        context.transition_texture(&textures.history[write], ResourceUse::UnorderedAccess)?;
        compute::dispatch(
            context,
            temporal_pipeline,
            set,
            &constants.words,
            width,
            height,
        )?;
        context.transition_texture(output, ResourceUse::ShaderRead)?;
        context.transition_texture(&textures.history[write], ResourceUse::ShaderRead)?;

        self.last_view_proj = Some(camera.view_proj);
        self.history.advance(reset);
        self.frames += 1;
        self.status = "hand denoise: ready".to_owned();
        counter!("rt.hand_denoise.frames").inc();
        if self.frames == 1 {
            evidence(format!(
                "[rt-hand] first hand denoise dispatch: {width}x{height} strength={:.2} \
                 radius={} ({}) blend={:.2} guide={}({}) depth={} mv={} reset={} parity={} \
                 out=R16F",
                self.config.strength,
                self.config.radius(),
                self.config.taps(),
                self.config.history_weight(),
                mode.value(),
                mode.label(),
                if mode == GuideMode::None {
                    "MISSING"
                } else {
                    "REAL"
                },
                if mode.can_reproject() {
                    "DERIVED"
                } else {
                    "NONE"
                },
                u8::from(reset),
                parity,
            ));
        } else if self.frames % 600 == 0 {
            evidence(format!(
                "[rt-hand] ok #{}: {width}x{height} guide={}({}) depth={} mv={} resets={} \
                 parity={}",
                self.frames,
                mode.value(),
                mode.label(),
                if mode == GuideMode::None {
                    "MISSING"
                } else {
                    "REAL"
                },
                if mode.can_reproject() {
                    "DERIVED"
                } else {
                    "NONE"
                },
                self.history.resets(),
                parity,
            ));
        }
        Ok(())
    }

    /// Log a skip with the first-then-every-600 cadence.
    pub fn log_skip(&self, reason: &str) {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SKIPS: AtomicU64 = AtomicU64::new(0);
        let n = SKIPS.fetch_add(1, Ordering::Relaxed) + 1;
        if n == 1 || n % 600 == 0 {
            evidence(format!("[rt-hand] dispatch skipped #{n}: {reason}"));
        }
    }

    fn ensure_pipelines(&mut self, device: &Device) -> Result<(), DxrError> {
        if self.spatial_pipeline.is_none() {
            self.spatial_pipeline = Some(ComputePipeline::create(
                device,
                ShaderId::HandDenoiseSpatial,
                SRV_COUNT,
                UAV_COUNT,
                CONSTANT_DWORDS as u32,
            )?);
        }
        if self.temporal_pipeline.is_none() {
            self.temporal_pipeline = Some(ComputePipeline::create(
                device,
                ShaderId::HandDenoiseTemporal,
                SRV_COUNT,
                UAV_COUNT,
                CONSTANT_DWORDS as u32,
            )?);
        }
        Ok(())
    }

    fn ensure_textures(
        &mut self,
        device: &Device,
        context: &mut CommandContext,
        width: u32,
        height: u32,
    ) -> Result<(), DxrError> {
        if self
            .textures
            .as_ref()
            .is_some_and(|textures| textures.width == width && textures.height == height)
        {
            if let Some(textures) = self.textures.as_mut() {
                textures.initialize(device, context)?;
            }
            return Ok(());
        }
        // A resize drops the old targets; wait the device first so no in-flight frame can still
        // reference them (the oracle's resize path does the same).
        if self.textures.is_some() {
            device.wait_idle(None)?;
        }
        let hist = |device: &Device| -> Result<Texture, DxrError> {
            output_texture(device, width, height)
        };
        let mut textures = HandTextures {
            width,
            height,
            spatial: rgba16f_texture(device, width, height)?,
            history: [hist(device)?, hist(device)?],
            dummy_depth: simple_texture(device, crate::stats::R32F_ORDINAL)?,
            dummy_rgba_srv: simple_texture(device, RGBA16F_ORDINAL)?,
            dummy_rgba_uav: simple_uav_texture(device, RGBA16F_ORDINAL)?,
            sources: Vec::new(),
            initialized: false,
        };
        // Store before the one-time uploads: if an upload fails after a copy was recorded, the
        // textures must stay alive (dropping them would free a resource the open list references).
        // The initialise flag stays false, so the next frame retries the (idempotent) uploads.
        let initialized = textures.initialize(device, context);
        self.textures = Some(textures);
        initialized?;
        self.force_reset = true;
        evidence(format!(
            "hand denoise: targets allocated {width}x{height} spatial=RGBA16F history=R16Fx{} \
             out=caller-R16F",
            HISTORY_TEXTURES
        ));
        Ok(())
    }
}

impl HandTextures {
    fn initialize(
        &mut self,
        device: &Device,
        context: &mut CommandContext,
    ) -> Result<(), DxrError> {
        if self.initialized {
            return Ok(());
        }
        let mut depth_source = upload_buffer(device, &[1.0f32])?;
        context.copy_buffer_to_texture(
            device,
            &mut depth_source,
            0,
            1,
            1,
            &self.dummy_depth,
            0,
            0,
            0,
            0,
            1,
            1,
        )?;
        self.sources.push(depth_source);
        for texture in [&self.dummy_rgba_srv, &self.dummy_rgba_uav] {
            let mut source = upload_buffer(device, &[0.0f32, 0.0, 0.0, 0.0])?;
            context.copy_buffer_to_texture(
                device,
                &mut source,
                0,
                1,
                1,
                texture,
                0,
                0,
                0,
                0,
                1,
                1,
            )?;
            self.sources.push(source);
        }
        self.initialized = true;
        Ok(())
    }
}

fn rgba16f_texture(device: &Device, width: u32, height: u32) -> Result<Texture, DxrError> {
    let description =
        TextureDescription::texture_2d(GpuFormat::try_new(RGBA16F_ORDINAL)?, width, height)?
            .with_usage(TextureUsage::from_raw(
                TextureUsage::TEXTURE_BINDING | TextureUsage::UAV,
            ))?;
    Ok(Texture::create(device, &description)?)
}

fn output_texture(device: &Device, width: u32, height: u32) -> Result<Texture, DxrError> {
    let description =
        TextureDescription::texture_2d(GpuFormat::try_new(R16F_ORDINAL)?, width, height)?
            .with_usage(TextureUsage::from_raw(
                TextureUsage::TEXTURE_BINDING | TextureUsage::UAV,
            ))?;
    Ok(Texture::create(device, &description)?)
}

fn simple_texture(device: &Device, ordinal: u32) -> Result<Texture, DxrError> {
    let description = TextureDescription::texture_2d(GpuFormat::try_new(ordinal)?, 1, 1)?
        .with_usage(TextureUsage::from_raw(TextureUsage::TEXTURE_BINDING))?;
    Ok(Texture::create(device, &description)?)
}

/// A 1x1 texture usable as both SRV and UAV (pass A's unused `u1` stand-in).
fn simple_uav_texture(device: &Device, ordinal: u32) -> Result<Texture, DxrError> {
    let description = TextureDescription::texture_2d(GpuFormat::try_new(ordinal)?, 1, 1)?
        .with_usage(TextureUsage::from_raw(
            TextureUsage::TEXTURE_BINDING | TextureUsage::UAV,
        ))?;
    Ok(Texture::create(device, &description)?)
}

/// A small UPLOAD buffer holding `pixels` (one f32 = R32F, four f32 = RGBA16F).
fn upload_buffer(device: &Device, pixels: &[f32]) -> Result<Buffer, DxrError> {
    let bytes = if pixels.len() == 1 {
        pixels[0].to_le_bytes().to_vec()
    } else {
        let mut bytes = Vec::with_capacity(pixels.len() * 2);
        for value in pixels {
            bytes.extend_from_slice(&f32_to_half(*value).to_le_bytes());
        }
        bytes
    };
    let size = bytes.len() as u64;
    let mut buffer = Buffer::create(
        device,
        BufferUsage::UPLOAD,
        BufferDescription::for_buffer(4, size.max(4))?,
    )?;
    let mut mapped = buffer.map(MapAccess::Write, 0, size)?;
    mapped.as_mut_slice().copy_from_slice(&bytes);
    buffer.unmap();
    Ok(buffer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_is_five_srvs_and_two_uavs_with_named_slots() {
        assert_eq!(SRV_COUNT, 5);
        assert_eq!(UAV_COUNT, 2);
        assert_eq!(SRV_COUNT + UAV_COUNT, 7, "the oracle's 7-descriptor table");
        for (index, slot) in [
            HandSrv::Visibility,
            HandSrv::Depth,
            HandSrv::Guide,
            HandSrv::Motion,
            HandSrv::History,
        ]
        .into_iter()
        .enumerate()
        {
            assert_eq!(slot as usize, index);
        }
        assert_eq!(HandUav::Output as u32, 0);
        assert_eq!(HandUav::HistoryOut as u32, 1);
    }

    #[test]
    fn the_constants_block_is_48_dwords_and_the_setters_land() {
        assert_eq!(CONSTANT_DWORDS * 4, 192);
        assert_eq!(std::mem::size_of::<HandConstants>(), 48 * 4);
        let identity: [f32; 16] = [
            1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
        ];
        let mut constants = HandConstants::zeroed();
        constants.set_matrices(&identity, &identity);
        constants.set_camera_position([1.0, 2.0, 3.0]);
        constants.set_size(857, 482);
        constants.set_filter(2.0, 0.12, 0.02, 2);
        constants.set_temporal(0.85, true, 96.0, 1);
        assert_eq!(f32::from_bits(constants.words[0]), 1.0, "InvVP");
        assert_eq!(f32::from_bits(constants.words[16]), 1.0, "PrevVP");
        assert_eq!(f32::from_bits(constants.words[32]), 1.0, "camera x");
        assert_eq!(f32::from_bits(constants.words[34]), 3.0, "camera z");
        assert_eq!(f32::from_bits(constants.words[36]), 857.0);
        assert_eq!(f32::from_bits(constants.words[39]), 1.0 / 482.0);
        assert_eq!(f32::from_bits(constants.words[40]), 2.0, "radius");
        assert_eq!(f32::from_bits(constants.words[43]), 2.0, "guide mode");
        assert!((f32::from_bits(constants.words[44]) - 0.85).abs() < 1e-6);
        assert_eq!(f32::from_bits(constants.words[45]), 1.0, "reset");
        assert_eq!(f32::from_bits(constants.words[46]), 96.0);
        assert_eq!(f32::from_bits(constants.words[47]), 1.0, "parity");
    }

    #[test]
    fn history_parity_swaps_and_the_first_frame_resets() {
        let mut history = HandHistory::default();
        assert_eq!(history.read(), 0);
        assert_eq!(history.write(), 1);
        assert!(history.needs_reset());
        history.advance(true);
        assert_eq!(history.read(), 1);
        assert_eq!(history.write(), 0);
        assert_eq!(history.frames(), 1);
        assert_eq!(history.resets(), 1);
        assert!(!history.needs_reset());
        history.request_reset();
        assert!(history.needs_reset());
        history.advance(true);
        assert_eq!(history.resets(), 3);
    }

    #[test]
    fn the_strength_mapping_is_the_oracle_derive() {
        let low = HandConfig {
            enabled: true,
            strength: 0.60,
        };
        assert_eq!(low.radius(), 1);
        assert_eq!(low.taps(), "3x3");
        assert!((low.history_weight() - 0.77).abs() < 1e-6);
        let high = HandConfig {
            enabled: true,
            strength: 0.70,
        };
        assert_eq!(high.radius(), 2, ">= 0.70 selects 5x5");
        assert!((high.history_weight() - 0.815).abs() < 1e-6);
        let clamped = HandConfig {
            enabled: true,
            strength: 1.0,
        };
        assert!((clamped.history_weight() - 0.95).abs() < 1e-6);
    }

    #[test]
    fn the_guide_modes_encode_the_available_sources() {
        assert_eq!(GuideMode::None.value(), 0);
        assert_eq!(GuideMode::RawDepth.value(), 1);
        assert_eq!(GuideMode::RawDepthNormals.value(), 2);
        assert_eq!(GuideMode::LinearDepthNormals.value(), 3);
        assert_eq!(GuideMode::RawDepth.depth_tolerance(), 0.02);
        assert_eq!(GuideMode::LinearDepthNormals.depth_tolerance(), 1.0);
        assert!(GuideMode::RawDepth.can_reproject());
        assert!(GuideMode::RawDepthNormals.can_reproject());
        assert!(!GuideMode::None.can_reproject());
        assert!(!GuideMode::LinearDepthNormals.can_reproject());
    }

    #[test]
    fn the_hlsl_passes_declare_their_contract() {
        let spatial = redstone_shaders::source(redstone_shaders::ShaderId::HandDenoiseSpatial);
        let temporal = redstone_shaders::source(redstone_shaders::ShaderId::HandDenoiseTemporal);
        for (source, needles) in [
            (
                spatial,
                &[
                    "RawMask : register(t0)",
                    "DepthTex : register(t1)",
                    "GuideTex : register(t2)",
                    "SpatialOut : register(u0)",
                    "register(b0)",
                    "useNormals",
                ][..],
            ),
            (
                temporal,
                &[
                    "SpatialTex : register(t0)",
                    "MotionTex : register(t2)",
                    "HistoryTex : register(t3)",
                    "OutputOut : register(u0)",
                    "HistoryOut : register(u1)",
                    "Temporal.y > 0.5",
                ][..],
            ),
        ] {
            for needle in needles {
                assert!(source.contains(needle), "missing {needle}");
            }
        }
        // Both passes share the documented 48-DWORD order (the Rust setters use these offsets).
        for source in [spatial, temporal] {
            let order = [
                "float4x4 InvVP;",
                "float4x4 PrevVP;",
                "float4 CameraPos;",
                "float4 Size;",
                "float4 Filter;",
                "float4 Temporal;",
            ];
            let mut offset = 0;
            for declaration in order {
                let position = source
                    .find(declaration)
                    .unwrap_or_else(|| panic!("missing {declaration}"));
                assert!(
                    position > offset,
                    "{declaration} is out of the documented order"
                );
                offset = position;
            }
        }
        // The fallback is a shader flag, not a separate PSO.
        assert!(spatial.contains("Filter.w"));
        assert!(spatial.contains("guideMode > 0.5"));
        // Motion is derived from depth + matrices, not read from an MV texture.
        assert!(temporal.contains("mul(PrevVP"));
    }
}
