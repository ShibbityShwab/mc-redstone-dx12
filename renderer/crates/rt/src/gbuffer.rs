//! W4.7 G-buffer: the canonical guide set, its named descriptor slots and the 48-DWORD
//! constants block, plus the `cs_6_0` compute dispatch that writes the guides.
//!
//! The pass is a behavioural port of `native/src/rt_gbuffer.cpp` with two deliberate contract
//! changes:
//!
//! * **Named slots, no base-offset arithmetic.** 10 SRVs live in their own table at `t0..t9`; the
//!   6 UAVs live in a second table at `u0..u5`. The C++ oracle merged them on one table with the
//!   UAV range based at descriptor offset 5 (`kUavBase = kSrvCount`, `rt_gbuffer.cpp:90-92`), the
//!   exact "write a guide into t0" hazard class this layout removes.
//! * **A 56-DWORD constant block that the HLSL declares word for word.** `InvVP` (16), `CurVP`
//!   (16), `CameraPos` (4), `Sun` (4), `Size` (4), `Flags` (4), the LabPBR header (4) and `PrevW`
//!   (4, the previous frame's W row for the motion guide's linear-depth delta).
//!
//! Outputs (one 3-slot frame ring, `RGBA16F`/`R32F`, left in `NON_PIXEL_SHADER_RESOURCE`):
//! normals `(octa RG | roughness | material)`, diffuse/specular albedo (sqrt-encoded),
//! `linearDepth` `0 = sky`, motion `(prevUV-curUV, prevZ-curZ)`, hit count.
//!
//! **No-surface classification.** A texel is "no surface" exactly when the raw reversed-Z depth
//! satisfies the shared [`SkyDepth::is_sky`] rule (`<= 3e-4`): sky, the 26.4 far-plane sky band and
//! cloud/transparent texels share that band (the parity pose's clouds are ~319 blocks out,
//! reversed-Z 1.57e-4) — the same rule the NRC sky guard already applies. Those texels get the
//! `linearDepth = 0` sentinel and neutral guides, so the Ray
//! Regeneration denoiser passes them through (`linearDepthBounds`) and the RR resolve's own
//! `linZ == 0` guard leaves their visibility at 1. Before this, only an *exactly* zero depth was
//! sky, so cloud pixels ran AMD's surface contract with a depth-derived normal and an albedo
//! estimated from the alpha-blended cloud colour, which is ill-posed and produced a streaked
//! visibility field over the cloud footprint.
//!
//! The depth handle is the one the mask dispatch received; the motion handle is the shared FSR4
//! capture's MV texture (the same one `native/src/rt_gbuffer.cpp` consumes), supplied by the JNI
//! layer. The status line reports which guides were REAL.

#![allow(unsafe_code)] // the guide readback records D3D12 copies; the block carries a SAFETY note.

use redstone_diag::{counter, evidence};
use redstone_gpu::Device;
use redstone_gpu::GpuFormat;
use redstone_gpu::cmd::CommandContext;
use redstone_gpu::contracts::{BufferDescription, SkyDepth, StrideBytes};
use redstone_gpu::descriptor::DescriptorWriter;
use redstone_gpu::resource::{
    Buffer, BufferUsage, MapAccess, ResourceUse, SrvViewDescription, Texture, TextureDescription,
    TextureUsage, UavViewDescription,
};
use redstone_shaders::ShaderId;

use crate::compute::{self, ComputePipeline};
use crate::dxr::DxrError;
use crate::materials::MaterialView;
use crate::stats::{self, R32F_ORDINAL, RGBA16F_ORDINAL};

/// SRVs in the guide table (`t0..t9`).
pub const SRV_COUNT: u32 = 10;

/// UAVs in the guide table (`u0..u5`).
pub const UAV_COUNT: u32 = 6;

/// Root-constant DWORDs: the camera/size/flags block (48) + the LabPBR header (4) + `PrevW` (4).
pub const CONSTANT_DWORDS: usize = 56;

/// The reversed-Z epsilon that separates a "no surface" texel (sky, the 26.4 far-plane sky band,
/// cloud/transparent pixels) from real geometry.
///
/// This is the shared [`SkyDepth::FAR_EPSILON`] rule the NRC sky guard (`IsSkyDepth`) uses, and the
/// value the guide HLSL (`GBUF_SKY_EPS`) declares. The two must stay equal: the guide writes the
/// `linearDepth = 0` sentinel for exactly these texels so the Ray Regeneration denoiser's
/// `linearDepthBounds` passthrough and the resolve's `linZ == 0` guard leave clouds untouched.
pub const NO_SURFACE_DEPTH_EPSILON: f32 = SkyDepth::FAR_EPSILON;

/// AMD denoiser material-type IDs (`denoising.md` §5.4): `0` = opaque/unknown, `1` = foliage /
/// cutout, `2` = water. The guide's normals A channel stores the normalized fraction `id / 3` in
/// `[0, 1]`; the C++ oracle stored the raw id (`2.0`) instead.
pub const MATERIAL_TYPE_DEFAULT: f32 = 0.0;
/// Foliage/cutout class (a LabPBR leaves row; Java flag bit 3). The guide still writes this only
/// when the material grid covers the pixel — unknown blocks stay [`MATERIAL_TYPE_DEFAULT`].
pub const MATERIAL_TYPE_FOLIAGE: f32 = 1.0 / 3.0;
/// Water class (the frontend water mask, `rt_gbuffer.hlsl`'s `isWater`).
pub const MATERIAL_TYPE_WATER: f32 = 2.0 / 3.0;

/// Map a normalized material-type fraction from the guide A channel back to its class id.
///
/// The guide stores the values through `RGBA16F`, so `2/3` reads back as `0.66699…`; the thresholds
/// sit between the three valid fractions rather than comparing for equality. The old raw-id value
/// (`2.0`) still maps to water, which keeps a mixed-version readback interpretable.
#[must_use]
pub fn material_type_id(material_type: f32) -> u32 {
    if material_type >= 0.5 {
        2
    } else if material_type >= 1.0 / 6.0 {
        1
    } else {
        0
    }
}

/// `true` when a raw reversed-Z depth is "no surface" (sky/cloud/far) by the shared [`SkyDepth`]
/// oracle. This is the CPU mirror of the HLSL `isSky` test; the two are pinned together by
/// `the_hlsl_uses_the_shared_no_surface_epsilon`.
#[must_use]
pub fn is_no_surface_depth(reversed_z: f32) -> bool {
    SkyDepth::is_sky(reversed_z)
}

/// Frame-ring slots (one complete guide set per in-flight frame).
pub const RING_SLOTS: u32 = 3;

/// The oracle waits 30 frames after an enable before the one-shot guide readback; the first
/// frames can still show the previous slot's content.
pub const GUIDE_READBACK_MIN_FRAMES: u64 = 30;

/// The Java camera block (`Dx12RtShadowDriver.cameraBlock`): five 4x4 matrices plus camera xyz
/// and the light direction.
pub const CAMERA_BLOCK_FLOATS: usize = 86;

/// Named SRV slots (t register = index).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GbufSrv {
    /// Scene depth (`R32F`/`D32F`, reversed-Z).
    Depth = 0,
    /// Motion vectors (`RG16F`, pixels).
    Motion = 1,
    /// Sun visibility mask (`RGBA16F`).
    Visibility = 2,
    /// World colour copy (`RGBA16F`).
    Colour = 3,
    /// Water mask (`R32F`).
    WaterMask = 4,
    /// LabPBR table slot 0 (unused until W4.10).
    Material0 = 5,
    /// LabPBR table slot 1.
    Material1 = 6,
    /// LabPBR table slot 2.
    Material2 = 7,
    /// LabPBR grid slot.
    Material3 = 8,
    /// LabPBR flags/hash slot.
    Material4 = 9,
}

/// Named UAV slots (u register = index).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GbufUav {
    /// Octahedral normal RG in [0,1] | roughness | material type.
    Normals = 0,
    /// Sqrt-encoded diffuse albedo.
    DiffuseAlbedo = 1,
    /// Sqrt-encoded specular albedo.
    SpecularAlbedo = 2,
    /// Linear view depth; `0 = sky`.
    LinearDepth = 3,
    /// `(prevUV-curUV, prevZ-curZ)`.
    Motion = 4,
    /// One-hit counter for the diagnostic status line.
    HitCount = 5,
}

/// The six guide outputs of one ring slot, in `GbufUav` order.
#[derive(Debug)]
pub struct GuideSlot {
    /// `u0` normals.
    pub normals: Texture,
    /// `u1` diffuse albedo.
    pub diffuse_albedo: Texture,
    /// `u2` specular albedo.
    pub specular_albedo: Texture,
    /// `u3` linear depth.
    pub linear_depth: Texture,
    /// `u4` motion.
    pub motion: Texture,
    /// `u5` hit count.
    pub hit_count: Texture,
}

impl GuideSlot {
    fn create(device: &Device, width: u32, height: u32) -> Result<Self, DxrError> {
        Ok(Self {
            normals: output_texture(device, RGBA16F_ORDINAL, width, height)?,
            diffuse_albedo: output_texture(device, RGBA16F_ORDINAL, width, height)?,
            specular_albedo: output_texture(device, RGBA16F_ORDINAL, width, height)?,
            linear_depth: output_texture(device, R32F_ORDINAL, width, height)?,
            motion: output_texture(device, RGBA16F_ORDINAL, width, height)?,
            hit_count: output_texture(device, R32F_ORDINAL, width, height)?,
        })
    }

    fn uav(&self, slot: GbufUav) -> &Texture {
        match slot {
            GbufUav::Normals => &self.normals,
            GbufUav::DiffuseAlbedo => &self.diffuse_albedo,
            GbufUav::SpecularAlbedo => &self.specular_albedo,
            GbufUav::LinearDepth => &self.linear_depth,
            GbufUav::Motion => &self.motion,
            GbufUav::HitCount => &self.hit_count,
        }
    }

    /// The UAV textures in `GbufUav` order.
    pub fn uavs(&self) -> [&Texture; UAV_COUNT as usize] {
        [
            &self.normals,
            &self.diffuse_albedo,
            &self.specular_albedo,
            &self.linear_depth,
            &self.motion,
            &self.hit_count,
        ]
    }
}

/// The named input handles of one frame. Missing slots bind the pass's 1x1 dummy textures.
#[derive(Default, Clone, Copy)]
pub struct GbufferInputs<'a> {
    /// Scene depth (reversed-Z); `None` makes every texel sky.
    pub depth: Option<&'a Texture>,
    /// Motion vectors in pixels (the shared FSR4 capture's MV texture); `None` writes a zero guide
    /// and the provenance line reports `motion=MISSING`.
    pub motion: Option<&'a Texture>,
    /// Sun visibility mask.
    pub visibility: Option<&'a Texture>,
    /// World colour copy for the albedo estimate.
    pub colour: Option<&'a Texture>,
    /// `R32F` water mask (`0 = no water at this pixel`).
    pub water_mask: Option<&'a Texture>,
}

impl GbufferInputs<'_> {
    /// Names of the guides that are real this frame, for the provenance line.
    pub fn provenance(&self) -> (&'static str, &'static str, &'static str) {
        (
            if self.depth.is_some() {
                "REAL"
            } else {
                "MISSING"
            },
            if self.motion.is_some() {
                "REAL"
            } else {
                "MISSING"
            },
            if self.water_mask.is_some() {
                "REAL"
            } else {
                "absent"
            },
        )
    }
}

/// The Java `float[86]` camera block, parsed with the layout `Dx12RtShadowDriver.buildCameraBlock`
/// writes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CameraBlock {
    /// World -> clip (current frame), Java floats 0..15.
    pub view_proj: [f32; 16],
    /// Clip -> world (current frame), Java floats 16..31.
    pub inv_view_proj: [f32; 16],
    /// World -> clip (previous frame), Java floats 32..47.
    pub prev_view_proj: [f32; 16],
    /// World -> view rotation, Java floats 48..63.
    pub view: [f32; 16],
    /// Projection, Java floats 64..79.
    pub projection: [f32; 16],
    /// Camera world position, Java floats 80..82.
    pub position: [f32; 3],
    /// Light -> target direction, Java floats 83..85 (`-sunTowards`).
    pub light_direction: [f32; 3],
}

impl CameraBlock {
    /// Parse the 86-float block. Rejects a short block or a non-finite matrix/vector: a NaN in
    /// `InvVP` would write garbage guides, so the frame fails honestly instead.
    pub fn parse(floats: &[f32]) -> Result<Self, DxrError> {
        if floats.len() < CAMERA_BLOCK_FLOATS {
            return Err(DxrError::ComputeDispatch {
                reason: format!(
                    "camera block has {} float(s), expected {CAMERA_BLOCK_FLOATS}",
                    floats.len()
                ),
            });
        }
        let matrix = |offset: usize| -> [f32; 16] {
            let mut value = [0.0f32; 16];
            value.copy_from_slice(&floats[offset..offset + 16]);
            value
        };
        let block = Self {
            view_proj: matrix(0),
            inv_view_proj: matrix(16),
            prev_view_proj: matrix(32),
            view: matrix(48),
            projection: matrix(64),
            position: [floats[80], floats[81], floats[82]],
            light_direction: [floats[83], floats[84], floats[85]],
        };
        for (what, values) in [
            ("viewProj", &block.view_proj),
            ("invViewProj", &block.inv_view_proj),
            ("prevViewProj", &block.prev_view_proj),
            ("view", &block.view),
            ("projection", &block.projection),
        ] {
            if !values.iter().all(|value| value.is_finite()) {
                return Err(DxrError::ComputeDispatch {
                    reason: format!("camera block {what} has a non-finite element"),
                });
            }
        }
        if !block.position.iter().all(|value| value.is_finite()) {
            return Err(DxrError::ComputeDispatch {
                reason: "camera block position is non-finite".to_owned(),
            });
        }
        if !block.light_direction.iter().all(|value| value.is_finite()) {
            return Err(DxrError::ComputeDispatch {
                reason: "camera block light direction is non-finite".to_owned(),
            });
        }
        Ok(block)
    }

    /// The sun direction the shader wants (`towards the sun`), normalized, with the oracle's
    /// +Y fallback for a degenerate light direction.
    pub fn sun_towards(&self) -> [f32; 3] {
        let sign = -1.0f32;
        let direction = [
            sign * self.light_direction[0],
            sign * self.light_direction[1],
            sign * self.light_direction[2],
        ];
        let length = (direction[0] * direction[0]
            + direction[1] * direction[1]
            + direction[2] * direction[2])
            .sqrt();
        if length < 1e-6 {
            [0.0, 1.0, 0.0]
        } else {
            [
                direction[0] / length,
                direction[1] / length,
                direction[2] / length,
            ]
        }
    }
}

/// Pass tuning (the oracle's `GbufConfig`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GbufferConfig {
    /// Enabled by the driver exactly while `rt_denoise=1` needs the guides (not a user switch).
    pub enabled: bool,
    /// Roughness of the default opaque-block class.
    pub default_roughness: f32,
    /// Roughness assigned to the water class.
    pub water_roughness: f32,
    /// Gamma the world shaders encoded into the colour target (albedo estimate only).
    pub colour_gamma: f32,
    /// Ambient weight in the illuminant model.
    pub ambient: f32,
    /// Sun radiance scale in the illuminant model.
    pub sun_strength: f32,
    /// Material type written for the water class (`id / 3`, see [`MATERIAL_TYPE_WATER`]).
    pub water_material_type: f32,
}

impl Default for GbufferConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            default_roughness: 0.70,
            water_roughness: 0.05,
            colour_gamma: 2.2,
            ambient: 0.30,
            sun_strength: 0.85,
            water_material_type: MATERIAL_TYPE_WATER,
        }
    }
}

/// The 56-DWORD constants block, in the shader's register order.
#[derive(Debug, Clone, Copy)]
pub struct GbufConstants {
    /// 56 words: `InvVP` (16), `CurVP` (16), `CameraPos` (4), `Sun` (4), `Size` (4), `Flags` (4),
    /// the LabPBR header `materialRows`/`tableHashSlots`/`sectionHashSlots`/`materialPad` (4) and
    /// `PrevW` (4, the previous frame's W row for the motion guide's linear-depth delta).
    pub words: [u32; CONSTANT_DWORDS],
}

impl Default for GbufConstants {
    fn default() -> Self {
        Self::zeroed()
    }
}

impl GbufConstants {
    /// All zero.
    pub const fn zeroed() -> Self {
        Self {
            words: [0; CONSTANT_DWORDS],
        }
    }

    /// Build from the float block in the documented order.
    pub fn from_floats(floats: &[f32; CONSTANT_DWORDS]) -> Self {
        let mut words = [0u32; CONSTANT_DWORDS];
        for (word, value) in words.iter_mut().zip(floats) {
            *word = value.to_bits();
        }
        Self { words }
    }

    /// `InvVP` at words 0..15, `CurVP` at 16..31 and `PrevW` at 52..55.
    ///
    /// `PrevW` is the W row of the previous frame's world->clip matrix: the same layout the C++
    /// oracle copies (`memcpy(pc.prevW, cam.prevViewProj + 12, sizeof(float) * 4)`), so the guide
    /// can write the FFX `motionVectors.z` contract (`PreviousLinearDepth - CurrentLinearDepth`).
    pub fn set_matrices(
        &mut self,
        inv_view_proj: &[f32; 16],
        view_proj: &[f32; 16],
        prev_view_proj: &[f32; 16],
    ) {
        for (index, value) in inv_view_proj.iter().enumerate() {
            self.words[index] = value.to_bits();
        }
        for (index, value) in view_proj.iter().enumerate() {
            self.words[16 + index] = value.to_bits();
        }
        for (index, value) in prev_view_proj[12..16].iter().enumerate() {
            self.words[52 + index] = value.to_bits();
        }
    }

    /// `CameraPos.xyz` at words 32..34 (`w = 1`).
    pub fn set_camera_position(&mut self, position: [f32; 3]) {
        for (index, value) in position.iter().enumerate() {
            self.words[32 + index] = value.to_bits();
        }
        self.words[35] = 1.0f32.to_bits();
    }

    /// `Sun = (towards sun, strength)` at words 36..39.
    pub fn set_sun(&mut self, direction: [f32; 3], strength: f32) {
        for (index, value) in direction.iter().enumerate() {
            self.words[36 + index] = value.to_bits();
        }
        self.words[39] = strength.to_bits();
    }

    /// `Size = (w, h, 1/w, 1/h)` at words 40..43.
    pub fn set_size(&mut self, width: u32, height: u32) {
        let w = width.max(1) as f32;
        let h = height.max(1) as f32;
        for (index, value) in [w, h, 1.0 / w, 1.0 / h].into_iter().enumerate() {
            self.words[40 + index] = value.to_bits();
        }
    }

    /// `Flags.x = frame`, `Flags.y = 1` when the depth guide is real, `Flags.z = 1` when the water
    /// mask is real, `Flags.w = 1` when the visibility mask is real.
    ///
    /// Every word is an IEEE-754 binary32 because the HLSL declares `float4 Flags` and compares
    /// the flags numerically; storing raw `0/1` integers would read back as subnormal floats.
    pub fn set_frame(&mut self, frame: u32, depth_real: bool) {
        self.words[44] = (frame as f32).to_bits();
        self.words[45] = (u8::from(depth_real) as f32).to_bits();
    }

    /// Water/visibility truth flags (`Flags.z` / `Flags.w`).
    pub fn set_sources(&mut self, water_real: bool, visibility_real: bool) {
        self.words[46] = (u8::from(water_real) as f32).to_bits();
        self.words[47] = (u8::from(visibility_real) as f32).to_bits();
    }

    /// The LabPBR header at words 48..51 (`uint materialRows`, `tableHashSlots`,
    /// `sectionHashSlots`, `materialPad`). These are integers: the HLSL declares `uint`s, unlike
    /// the float `Flags` block above.
    pub fn set_materials(&mut self, rows: u32, table_hash_slots: u32, section_hash_slots: u32) {
        self.words[48] = rows;
        self.words[49] = table_hash_slots;
        self.words[50] = section_hash_slots;
        self.words[51] = 0;
    }
}

/// The guide set's row layout, for the output descriptors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GuideLayout {
    /// SRV slots, in register order.
    pub srv: [GbufSrv; SRV_COUNT as usize],
    /// UAV slots, in register order.
    pub uav: [GbufUav; UAV_COUNT as usize],
}

/// The canonical layout the HLSL (`rt_gbuffer.hlsl`) declares.
pub const LAYOUT: GuideLayout = GuideLayout {
    srv: [
        GbufSrv::Depth,
        GbufSrv::Motion,
        GbufSrv::Visibility,
        GbufSrv::Colour,
        GbufSrv::WaterMask,
        GbufSrv::Material0,
        GbufSrv::Material1,
        GbufSrv::Material2,
        GbufSrv::Material3,
        GbufSrv::Material4,
    ],
    uav: [
        GbufUav::Normals,
        GbufUav::DiffuseAlbedo,
        GbufUav::SpecularAlbedo,
        GbufUav::LinearDepth,
        GbufUav::Motion,
        GbufUav::HitCount,
    ],
};

/// The one-decoded-value summary of a guide readback (the oracle's `gbuffer guides` line).
#[derive(Debug, Clone)]
pub struct GuideStats {
    /// The one-line summary the export returns and the ABI logs.
    pub summary: String,
    /// Ring slot that was read.
    pub slot: u32,
    /// Guide dimensions.
    pub width: u32,
    /// Guide dimensions.
    pub height: u32,
    /// Frames since the feature was enabled (the oracle's `framesSinceEnable`).
    pub frames: u64,
    /// Mean `N·L` against this frame's sun.
    pub mean_ndl: f64,
    /// Percentage of decoded normals with `N·L > 0`.
    pub normal_positive_pct: f64,
    /// Mean roughness.
    pub roughness_mean: f64,
    /// Minimum roughness.
    pub roughness_min: f64,
    /// Maximum roughness.
    pub roughness_max: f64,
    /// Percentage of pixels in material class 0.
    pub material0_pct: f64,
    /// Percentage of pixels in material class 1 (foliage/cutout).
    pub material1_pct: f64,
    /// Percentage of pixels in material class 2 (water).
    pub material2_pct: f64,
    /// Mean sqrt-encoded diffuse albedo.
    pub albedo_encoded_mean: f64,
    /// Maximum sqrt-encoded diffuse albedo.
    pub albedo_encoded_max: f64,
    /// Mean linear diffuse albedo (`enc^2`).
    pub albedo_linear_mean: f64,
    /// Linear albedo per channel.
    pub albedo_linear_rgb: [f64; 3],
    /// Percentage of pixels with a non-zero albedo (the oracle's `cover`).
    pub albedo_covered_pct: f64,
    /// Mean linear depth (0 on sky).
    pub linear_depth_mean: f64,
    /// Minimum linear depth.
    pub linear_depth_min: f64,
    /// Maximum linear depth.
    pub linear_depth_max: f64,
    /// Percentage of pixels whose linear depth is exactly 0 (sky / no surface).
    pub linear_depth_sky_pct: f64,
    /// Mean motion magnitude in pixels.
    pub motion_mean_px: f64,
    /// Maximum motion magnitude in pixels.
    pub motion_max_px: f64,
    /// Mean motion z term.
    pub motion_mean_z: f64,
    /// Percentage of pixels whose hit count is 1.
    pub hit_pct: f64,
    /// Five sampled rows down the frame (10/30/50/70/90%).
    pub bands: Vec<GuideBand>,
}

/// One sampled guide row.
#[derive(Debug, Clone)]
pub struct GuideBand {
    /// Row index.
    pub row: u32,
    /// Mean sqrt-encoded albedo.
    pub albedo_encoded_mean: f64,
    /// Mean linear depth.
    pub linear_depth_mean: f64,
    /// Percentage of the row that is sky.
    pub sky_pct: f64,
    /// Percentage of the row whose decoded normal faces the sun.
    pub normal_positive_pct: f64,
}

/// The 1x1 textures that stand in for absent inputs.
///
/// Every slot must be a valid descriptor (the tables are bound whole), and the guide formulas read
/// a missing motion/water value unconditionally in places, so the dummies are initialised rather
/// than left at D3D12's undefined new-resource contents.
#[derive(Debug)]
struct Dummies {
    /// 1x1 RGBA16F zero (motion, unused material slots).
    rgba_zero: Texture,
    /// 1x1 RGBA16F grey 0.4 (missing colour: the oracle's documented fallback).
    rgba_grey: Texture,
    /// 1x1 R32F zero (missing depth/water).
    r32_zero: Texture,
    /// Upload sources; kept alive because the GPU may still be copying them.
    sources: Vec<Buffer>,
    initialized: bool,
}

impl Dummies {
    fn create(device: &Device) -> Result<Self, DxrError> {
        let rgba_zero = simple_texture(device, RGBA16F_ORDINAL)?;
        let rgba_grey = simple_texture(device, RGBA16F_ORDINAL)?;
        let r32_zero = simple_texture(device, R32F_ORDINAL)?;
        Ok(Self {
            rgba_zero,
            rgba_grey,
            r32_zero,
            sources: Vec::new(),
            initialized: false,
        })
    }

    /// Record the one-time 1x1 uploads on the caller's open list.
    fn initialize(
        &mut self,
        device: &Device,
        context: &mut CommandContext,
    ) -> Result<(), DxrError> {
        if self.initialized {
            return Ok(());
        }
        let mut grey_source = upload_buffer(device, &[0.4f32, 0.4, 0.4, 1.0])?;
        context.copy_buffer_to_texture(
            device,
            &mut grey_source,
            0,
            1,
            1,
            &self.rgba_grey,
            0,
            0,
            0,
            0,
            1,
            1,
        )?;
        self.sources.push(grey_source);
        let mut zero_source = upload_buffer(device, &[0.0f32, 0.0, 0.0, 0.0])?;
        context.copy_buffer_to_texture(
            device,
            &mut zero_source,
            0,
            1,
            1,
            &self.rgba_zero,
            0,
            0,
            0,
            0,
            1,
            1,
        )?;
        self.sources.push(zero_source);
        let mut depth_source = upload_buffer(device, &[0.0f32])?;
        context.copy_buffer_to_texture(
            device,
            &mut depth_source,
            0,
            1,
            1,
            &self.r32_zero,
            0,
            0,
            0,
            0,
            1,
            1,
        )?;
        self.sources.push(depth_source);
        self.initialized = true;
        Ok(())
    }
}

/// Create a 1x1 sampleable texture with no initial clear.
fn simple_texture(device: &Device, ordinal: u32) -> Result<Texture, DxrError> {
    let description = TextureDescription::texture_2d(GpuFormat::try_new(ordinal)?, 1, 1)?
        .with_usage(TextureUsage::from_raw(TextureUsage::TEXTURE_BINDING))?;
    Ok(Texture::create(device, &description)?)
}

/// Create a UAV+SRV output texture of `ordinal` at `width x height`.
fn output_texture(
    device: &Device,
    ordinal: u32,
    width: u32,
    height: u32,
) -> Result<Texture, DxrError> {
    let description = TextureDescription::texture_2d(GpuFormat::try_new(ordinal)?, width, height)?
        .with_usage(TextureUsage::from_raw(
            TextureUsage::TEXTURE_BINDING | TextureUsage::UAV,
        ))?;
    Ok(Texture::create(device, &description)?)
}

/// A small UPLOAD buffer holding `pixels` (one f32 = R32F, four f32 = RGBA16F).
fn upload_buffer(device: &Device, pixels: &[f32]) -> Result<Buffer, DxrError> {
    // The compact source is repacked by W2's `copy_buffer_to_texture` when the row is not
    // 256-byte aligned, so a 4/8-byte source is legal.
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

/// IEEE-754 binary32 -> binary16 (the inverse of `stats::half_to_f32`; finite values only).
pub fn f32_to_half(value: f32) -> u16 {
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

/// The LabPBR structured buffers the guide shader reads at `t5..t9`.
///
/// The oracle keeps these in `jni_bridge_p5.cpp`'s `gMaterialGpu` (UPLOAD heap, rewritten in place
/// on upload). The Rust port owns them next to the G-buffer pipeline so the descriptor set and the
/// data share one lifetime; a revision change rewrites the mapped data, capacity growth (world
/// load) waits the device first.
#[derive(Debug)]
struct MaterialBuffers {
    table: Buffer,
    table_hash: Buffer,
    flags: Buffer,
    grids: Buffer,
    section_hash: Buffer,
    /// Row capacity of `table`/`flags`.
    capacity_rows: u32,
    /// Section capacity of `grids`.
    capacity_sections: u32,
    /// Allocated table-hash slots (0 or the scene's 2048).
    table_hash_slots: u32,
    /// Allocated section-hash slots (0 or 4096).
    section_hash_slots: u32,
    table_rows: u32,
    grid_sections: u32,
    grid_cells: u32,
    flag_count: u32,
    revision: u64,
}

impl MaterialBuffers {
    fn empty(device: &Device) -> Result<Self, DxrError> {
        Ok(Self {
            table: upload_words(device, 16, &[0])?,
            table_hash: upload_words(device, 16, &[0, 0, 0, 0])?,
            flags: upload_words(device, 4, &[0])?,
            grids: upload_words(device, 4, &[0])?,
            section_hash: upload_words(device, 16, &[0, 0, 0, 0])?,
            capacity_rows: 0,
            capacity_sections: 0,
            table_hash_slots: 0,
            section_hash_slots: 0,
            table_rows: 0,
            grid_sections: 0,
            grid_cells: 0,
            flag_count: 0,
            revision: 0,
        })
    }

    /// Make the buffers hold `view`'s data. A no-op when the revision already matches.
    fn sync(&mut self, device: &Device, view: Option<MaterialView<'_>>) -> Result<(), DxrError> {
        let Some(view) = view.filter(|view| view.is_usable()) else {
            self.table_rows = 0;
            self.grid_sections = 0;
            self.grid_cells = 0;
            self.flag_count = 0;
            self.revision = view.map_or(0, |view| view.revision);
            return Ok(());
        };
        if view.revision == self.revision
            && self.table_rows == view.table_rows
            && self.grid_sections == view.grid_sections
        {
            return Ok(());
        }
        if self.capacity_rows < view.table_rows {
            device.wait_idle(None)?;
            let capacity = next_capacity(view.table_rows);
            self.table = upload_words(device, 16, &vec![0; capacity as usize * 4])?;
            self.flags = upload_words(device, 4, &vec![0; capacity as usize])?;
            self.capacity_rows = capacity;
        }
        if self.table_hash_slots < view.table_hash_slots {
            device.wait_idle(None)?;
            self.table_hash =
                upload_words(device, 16, &vec![0; view.table_hash_slots as usize * 4])?;
            self.table_hash_slots = view.table_hash_slots;
        }
        if self.capacity_sections < view.grid_sections {
            device.wait_idle(None)?;
            let capacity = next_capacity(view.grid_sections);
            self.grids = upload_words(
                device,
                4,
                &vec![0; capacity as usize * crate::materials::GRID_CELLS],
            )?;
            self.capacity_sections = capacity;
        }
        if self.section_hash_slots < view.section_hash_slots {
            device.wait_idle(None)?;
            self.section_hash =
                upload_words(device, 16, &vec![0; view.section_hash_slots as usize * 4])?;
            self.section_hash_slots = view.section_hash_slots;
        }
        write_words(&mut self.table, view.table)?;
        write_words(&mut self.table_hash, view.table_hash)?;
        write_words(&mut self.flags, view.flags)?;
        write_words(&mut self.grids, view.grids)?;
        write_words(&mut self.section_hash, view.section_hash)?;
        self.table_rows = view.table_rows;
        self.grid_sections = view.grid_sections;
        self.grid_cells = view.grid_cells;
        self.flag_count = view.flag_count;
        self.revision = view.revision;
        Ok(())
    }
}

/// Power-of-two capacity at least `required` (minimum 64).
fn next_capacity(required: u32) -> u32 {
    required.max(64).next_power_of_two()
}

/// Create an UPLOAD buffer of `words.len() * 4` bytes (at least one `stride`-sized element).
fn upload_words(device: &Device, stride: u32, words: &[u32]) -> Result<Buffer, DxrError> {
    let bytes = (words.len() as u64 * 4).max(u64::from(stride));
    let mut buffer = Buffer::create(
        device,
        BufferUsage::UPLOAD,
        BufferDescription::for_buffer(stride, bytes)?,
    )?;
    if !words.is_empty() {
        write_words(&mut buffer, words)?;
    }
    Ok(buffer)
}

/// Copy `words` into an UPLOAD buffer's mapping.
fn write_words(buffer: &mut Buffer, words: &[u32]) -> Result<(), DxrError> {
    if words.is_empty() {
        return Ok(());
    }
    {
        let mut mapped = buffer.map(MapAccess::Write, 0, (words.len() * 4) as u64)?;
        for (destination, word) in mapped.as_mut_slice().chunks_exact_mut(4).zip(words) {
            destination.copy_from_slice(&word.to_le_bytes());
        }
    }
    buffer.unmap();
    Ok(())
}

/// The W4.7 G-buffer runtime: pipeline, three guide rings, one-shot readback state.
#[derive(Debug, Default)]
pub struct GbufferRuntime {
    config: GbufferConfig,
    pipeline: Option<ComputePipeline>,
    dummies: Option<Dummies>,
    slots: Vec<GuideSlot>,
    width: u32,
    height: u32,
    frames: u64,
    frames_since_enable: u64,
    failures: u64,
    current_slot: u32,
    last_sun: [f32; 3],
    last_sun_strength: f32,
    last_depth_real: bool,
    last_motion_real: bool,
    last_water_real: bool,
    readback_done: bool,
    /// LabPBR structured buffers for `t5..t9`, created on the first dispatch.
    material_gpu: Option<MaterialBuffers>,
    /// Material rows in the most recent frame (0 = the shader's LabPBR lookup is off).
    last_material_rows: u32,
    /// Glass rows in the most recent table.
    last_glass_rows: u32,
    status: String,
}

impl GbufferRuntime {
    /// A disabled runtime with the oracle's default config.
    pub fn new() -> Self {
        Self {
            config: GbufferConfig::default(),
            status: "gbuffer: idle".to_owned(),
            ..Self::default()
        }
    }

    /// `dx12RtGbufferConfigure`: the driver-managed enable latch.
    pub fn set_enabled(&mut self, enabled: bool) -> bool {
        if self.config.enabled == enabled {
            return false;
        }
        self.config.enabled = enabled;
        if enabled {
            // A new enable starts a fresh guide generation: the readback is due once, and the
            // ring may still hold the previous consumer's frames.
            self.frames_since_enable = 0;
            self.readback_done = false;
            self.status = "gbuffer: enabled (waiting for the first dispatch)".to_owned();
        } else {
            self.status = "gbuffer: disabled (no consumer)".to_owned();
        }
        true
    }

    /// Whether the pass is enabled.
    pub const fn enabled(&self) -> bool {
        self.config.enabled
    }

    /// The oracle's `gbufIsReady`: enabled, at least one frame built, and every texture allocated.
    pub fn ready(&self) -> bool {
        self.config.enabled
            && self.frames > 0
            && self.width > 0
            && self.height > 0
            && self.slots.len() == RING_SLOTS as usize
    }

    /// The config currently applied.
    pub const fn config(&self) -> &GbufferConfig {
        &self.config
    }

    /// The ring slot written by the most recent successful frame.
    pub const fn current_slot(&self) -> u32 {
        self.current_slot
    }

    /// Frames built since creation.
    pub const fn frames(&self) -> u64 {
        self.frames
    }

    /// Failures reported by [`Self::frame`].
    pub const fn failures(&self) -> u64 {
        self.failures
    }

    /// The six guide textures of the most recent slot (for consumers and the readback).
    pub fn guide_slot(&self) -> Option<&GuideSlot> {
        self.slots.get(self.current_slot as usize)
    }

    /// The pipeline, once created (the probe asserts the build-time artifact provenance).
    pub fn pipeline(&self) -> Option<&ComputePipeline> {
        self.pipeline.as_ref()
    }

    /// Whether the one-shot readback is due: enabled, `frames_since_enable >= 30`, not yet taken.
    pub fn readback_due(&self) -> bool {
        self.config.enabled
            && !self.readback_done
            && self.ready()
            && self.frames_since_enable >= GUIDE_READBACK_MIN_FRAMES
    }

    /// The provenance line (`gbufProvenanceLine`), reporting which guides were REAL this frame.
    pub fn provenance_line(&self) -> String {
        let (depth, motion, _water) = (
            if self.last_depth_real {
                "REAL"
            } else {
                "MISSING"
            },
            if self.last_motion_real {
                "REAL"
            } else {
                "MISSING"
            },
            if self.last_water_real {
                "REAL"
            } else {
                "absent"
            },
        );
        format!(
            "guides normal=DERIVED(depth,silhouette-guarded,SHARED) \
             albedo=ESTIMATED(colour/illuminant,sqrt-encoded,SHARED) \
             roughness=TABLE(default {:.2}{}) material=TABLE(0=opaque{}) \
             labpbr={} depth={depth} motion={motion} \
             no-surface=sky+cloud+far(reversed-Z<={:.1e}) signal=direct-diffuse",
            self.config.default_roughness,
            if self.last_water_real {
                format!("/water {:.2}", self.config.water_roughness)
            } else {
                " (water mask absent)".to_owned()
            },
            if self.last_water_real { "/2=water" } else { "" },
            if self.last_material_rows > 0 {
                format!(
                    "REAL(rows={}, glass={})",
                    self.last_material_rows, self.last_glass_rows
                )
            } else {
                "MISSING (no material table)".to_owned()
            },
            NO_SURFACE_DEPTH_EPSILON,
        )
    }

    /// One-line state for the periodic/per-frame status call (`gbufStatusText`).
    pub fn status_line(&self) -> String {
        format!(
            "gbuffer enabled={} frames={} fail={} {}x{} water={} | {} | {}",
            u8::from(self.config.enabled),
            self.frames,
            self.failures,
            self.width,
            self.height,
            if self.last_water_real {
                "REAL"
            } else {
                "absent"
            },
            self.status,
            self.provenance_line(),
        )
    }

    /// `dx12RtGbufferStatus`: the status line, plus the one-shot `gbuffer guides …` readback when
    /// it is due. The readback blocks (`deviceWaitIdle`) once, at least 30 frames after an enable.
    pub fn status_with_readback(&mut self, device: &Device) -> String {
        let mut line = self.status_line();
        if !self.readback_due() {
            return line;
        }
        self.readback_done = true;
        match self.readback_guide_stats(device) {
            Ok(stats) => {
                evidence(&stats.summary);
                line.push_str(" | ");
                line.push_str(&stats.summary);
            }
            Err(error) => {
                let reason = format!("gbuffer guides: {error}");
                evidence(&reason);
                line.push_str(" | ");
                line.push_str(&reason);
            }
        }
        line
    }

    /// The one-shot guide readback (`gbufGuideStatsIfDue`), ignoring the 30-frame gate.
    ///
    /// Reads the five guide UAVs the pass actually wrote and reports the quantities consumers use
    /// (decoded octa normal `N·L`, roughness/material class, linear albedo, sky linear depth,
    /// motion magnitude) plus five sampled rows.
    pub fn readback_guide_stats(&self, device: &Device) -> Result<GuideStats, DxrError> {
        let slot = self.guide_slot().ok_or_else(|| DxrError::MaskStats {
            reason: "no guide slot has been built".to_owned(),
        })?;
        let width = self.width;
        let height = self.height;
        if width == 0 || height == 0 {
            return Err(DxrError::MaskStats {
                reason: "guide set has no dimensions".to_owned(),
            });
        }
        let normals = stats::read_image(device, &slot.normals)?;
        let diffuse = stats::read_image(device, &slot.diffuse_albedo)?;
        let specular = stats::read_image(device, &slot.specular_albedo)?;
        let depth = stats::read_image(device, &slot.linear_depth)?;
        let motion = stats::read_image(device, &slot.motion)?;
        let hit = stats::read_image(device, &slot.hit_count)?;
        let count = f64::from(width) * f64::from(height);
        let sun = self.last_sun;
        let band_rows = stats::band_rows(height);

        let mut mean_ndl = 0.0f64;
        let mut positive = 0u64;
        let mut roughness_sum = 0.0f64;
        let mut roughness_min = f64::INFINITY;
        let mut roughness_max = f64::NEG_INFINITY;
        let mut material0 = 0u64;
        let mut material1 = 0u64;
        let mut material2 = 0u64;
        let mut albedo_encoded = 0.0f64;
        let mut albedo_encoded_max = 0.0f64;
        let mut albedo_linear = 0.0f64;
        let mut albedo_rgb = [0.0f64; 3];
        let mut albedo_covered = 0u64;
        let mut specular_encoded = 0.0f64;
        let mut linear_sum = 0.0f64;
        let mut linear_min = f64::INFINITY;
        let mut linear_max = f64::NEG_INFINITY;
        let mut sky = 0u64;
        let mut motion_sum = 0.0f64;
        let mut motion_max = 0.0f64;
        let mut motion_z = 0.0f64;
        let mut hit_count = 0u64;

        // Per-band accumulators.
        let mut band_stats = band_rows
            .iter()
            .map(|row| (*row, 0u64, 0.0f64, 0.0f64, 0.0f64, 0u64))
            .collect::<Vec<_>>();

        for y in 0..height {
            for x in 0..width {
                let n = normals.pixel(x, y);
                let decoded = octa_decode([n[0], n[1]]);
                let ndl = f64::from(decoded[0]) * f64::from(sun[0])
                    + f64::from(decoded[1]) * f64::from(sun[1])
                    + f64::from(decoded[2]) * f64::from(sun[2]);
                mean_ndl += ndl;
                if ndl > 0.0 {
                    positive += 1;
                }
                let rough = f64::from(n[2]);
                roughness_sum += rough;
                roughness_min = roughness_min.min(rough);
                roughness_max = roughness_max.max(rough);
                match material_type_id(n[3]) {
                    1 => material1 += 1,
                    2 => material2 += 1,
                    _ => material0 += 1,
                }
                let d = diffuse.pixel(x, y);
                let encoded = (f64::from(d[0]) + f64::from(d[1]) + f64::from(d[2])) / 3.0;
                albedo_encoded += encoded;
                albedo_encoded_max = albedo_encoded_max.max(encoded);
                if encoded > 1e-4 {
                    albedo_covered += 1;
                }
                for (channel, value) in albedo_rgb.iter_mut().enumerate() {
                    let lin = f64::from(d[channel]) * f64::from(d[channel]);
                    *value += lin;
                    albedo_linear += lin / 3.0;
                }
                let s = specular.pixel(x, y);
                specular_encoded += (f64::from(s[0]) + f64::from(s[1]) + f64::from(s[2])) / 3.0;
                let lin = f64::from(depth.pixel(x, y)[0]);
                linear_sum += lin;
                linear_min = linear_min.min(lin);
                linear_max = linear_max.max(lin);
                if lin == 0.0 {
                    sky += 1;
                }
                let m = motion.pixel(x, y);
                let magnitude =
                    (f64::from(m[0]) * f64::from(m[0]) + f64::from(m[1]) * f64::from(m[1])).sqrt()
                        * f64::from(width);
                motion_sum += magnitude;
                motion_max = motion_max.max(magnitude);
                motion_z += f64::from(m[2]);
                if hit.pixel(x, y)[0] > 0.5 {
                    hit_count += 1;
                }
            }
            if let Some(entry) = band_stats.iter_mut().find(|entry| entry.0 == y) {
                let mut row_albedo = 0.0f64;
                let mut row_depth = 0.0f64;
                let mut row_sky = 0u64;
                let mut row_positive = 0u64;
                for x in 0..width {
                    let n = normals.pixel(x, y);
                    let decoded = octa_decode([n[0], n[1]]);
                    let ndl = f64::from(decoded[0]) * f64::from(sun[0])
                        + f64::from(decoded[1]) * f64::from(sun[1])
                        + f64::from(decoded[2]) * f64::from(sun[2]);
                    if ndl > 0.0 {
                        row_positive += 1;
                    }
                    let d = diffuse.pixel(x, y);
                    row_albedo += (f64::from(d[0]) + f64::from(d[1]) + f64::from(d[2])) / 3.0;
                    let lin = f64::from(depth.pixel(x, y)[0]);
                    row_depth += lin;
                    if lin == 0.0 {
                        row_sky += 1;
                    }
                }
                let row_count = f64::from(width);
                *entry = (
                    y,
                    width as u64,
                    row_albedo / row_count,
                    row_depth / row_count,
                    100.0 * row_sky as f64 / row_count,
                    row_positive,
                );
            }
        }

        let bands = band_stats
            .iter()
            .map(
                |(row, _count, albedo, depth, sky_pct, positive)| GuideBand {
                    row: *row,
                    albedo_encoded_mean: *albedo,
                    linear_depth_mean: *depth,
                    sky_pct: *sky_pct,
                    normal_positive_pct: 100.0 * *positive as f64 / f64::from(width),
                },
            )
            .collect::<Vec<_>>();
        let band_text = bands
            .iter()
            .map(|band| {
                format!(
                    "y{} alb={:.3} linZ={:.3} sky={:.1}%",
                    band.row, band.albedo_encoded_mean, band.linear_depth_mean, band.sky_pct
                )
            })
            .collect::<Vec<_>>()
            .join(" ");

        let stats = GuideStats {
            summary: String::new(),
            slot: self.current_slot,
            width,
            height,
            frames: self.frames_since_enable,
            mean_ndl: mean_ndl / count,
            normal_positive_pct: 100.0 * positive as f64 / count,
            roughness_mean: roughness_sum / count,
            roughness_min,
            roughness_max,
            material0_pct: 100.0 * material0 as f64 / count,
            material1_pct: 100.0 * material1 as f64 / count,
            material2_pct: 100.0 * material2 as f64 / count,
            albedo_encoded_mean: albedo_encoded / count,
            albedo_encoded_max,
            albedo_linear_mean: albedo_linear / count,
            albedo_linear_rgb: [
                albedo_rgb[0] / count,
                albedo_rgb[1] / count,
                albedo_rgb[2] / count,
            ],
            albedo_covered_pct: 100.0 * albedo_covered as f64 / count,
            linear_depth_mean: linear_sum / count,
            linear_depth_min: linear_min,
            linear_depth_max: linear_max,
            linear_depth_sky_pct: 100.0 * sky as f64 / count,
            motion_mean_px: motion_sum / count,
            motion_max_px: motion_max,
            motion_mean_z: motion_z / count,
            hit_pct: 100.0 * hit_count as f64 / count,
            bands,
        };
        let specular_mean = specular_encoded / count;
        Ok(GuideStats {
            summary: format!(
                "gbuffer guides slot={} {}x{} frames={} | albedo(INPUT) encMean={:.3} \
                 encMax={:.3} linMean={:.3} linRGB={:.3}/{:.3}/{:.3} cover={:.1}% | \
                 normals meanNdotL={:.3} pos={:.1}% rough mean={:.2} min={:.2} max={:.2} \
                 mat0={:.1}% mat1={:.1}% mat2={:.1}% | linZ min={:.2} mean={:.2} max={:.2} sky={:.1}% | \
                 motion meanPx={:.2} maxPx={:.2} meanZ={:.3} | spec mean={:.3} | hit={:.1}% | \
                 sun=({:.3},{:.3},{:.3}) strength={:.2} | bands=[{}]",
                stats.slot,
                stats.width,
                stats.height,
                stats.frames,
                stats.albedo_encoded_mean,
                stats.albedo_encoded_max,
                stats.albedo_linear_mean,
                stats.albedo_linear_rgb[0],
                stats.albedo_linear_rgb[1],
                stats.albedo_linear_rgb[2],
                stats.albedo_covered_pct,
                stats.mean_ndl,
                stats.normal_positive_pct,
                stats.roughness_mean,
                stats.roughness_min,
                stats.roughness_max,
                stats.material0_pct,
                stats.material1_pct,
                stats.material2_pct,
                stats.linear_depth_min,
                stats.linear_depth_mean,
                stats.linear_depth_max,
                stats.linear_depth_sky_pct,
                stats.motion_mean_px,
                stats.motion_max_px,
                stats.motion_mean_z,
                specular_mean,
                stats.hit_pct,
                sun[0],
                sun[1],
                sun[2],
                self.last_sun_strength,
                band_text,
            ),
            ..stats
        })
    }

    /// Record one guide dispatch on the caller's open list.
    ///
    /// Returns the ring slot that was written; `Err` means nothing was recorded (or the recording
    /// failed before the dispatch), and the caller must report the failure honestly.
    #[allow(clippy::too_many_arguments)]
    pub fn frame(
        &mut self,
        device: &Device,
        context: &mut CommandContext,
        inputs: GbufferInputs<'_>,
        materials: Option<MaterialView<'_>>,
        camera: &CameraBlock,
        width: u32,
        height: u32,
    ) -> Result<u32, DxrError> {
        if !self.config.enabled {
            return Err(DxrError::ComputeDispatch {
                reason: "gbuffer disabled (no consumer)".to_owned(),
            });
        }
        if !context.is_open() {
            return Err(DxrError::ComputeDispatch {
                reason: "no open command list".to_owned(),
            });
        }
        if width == 0 || height == 0 {
            return Err(DxrError::ComputeDispatch {
                reason: format!("zero render size {width}x{height}"),
            });
        }
        if width > 8192 || height > 8192 {
            return Err(DxrError::ComputeDispatch {
                reason: format!("guide size {width}x{height} exceeds the 8192 cap"),
            });
        }
        self.ensure_pipeline(device)?;
        self.ensure_resources(device, width, height)?;
        self.ensure_dummies(device, context)?;
        if self.material_gpu.is_none() {
            self.material_gpu = Some(MaterialBuffers::empty(device)?);
        }
        if let Some(material_gpu) = self.material_gpu.as_mut() {
            material_gpu.sync(device, materials)?;
        }

        let set = compute::compute_set(context);
        let slot = &self.slots[set as usize];
        let dummies = self.dummies.as_ref().expect("ensured above");
        let pipeline = self.pipeline.as_ref().expect("ensured above");
        let material_buffers = self.material_gpu.as_ref().expect("ensured above");
        let material_rows = material_buffers.table_rows;
        let table_hash_slots = if material_rows > 0 {
            material_buffers.table_hash_slots
        } else {
            0
        };
        let section_hash_slots = if material_buffers.grid_sections > 0 {
            material_buffers.section_hash_slots
        } else {
            0
        };
        let glass_rows = if material_rows > 0 {
            materials.map_or(0, |view| view.glass_rows)
        } else {
            0
        };
        {
            let writer = DescriptorWriter::new(device, pipeline.heap());
            let textures: [&Texture; 5] = [
                inputs.depth.unwrap_or(&dummies.r32_zero),
                inputs.motion.unwrap_or(&dummies.rgba_zero),
                inputs.visibility.unwrap_or(&dummies.rgba_zero),
                inputs.colour.unwrap_or(&dummies.rgba_grey),
                inputs.water_mask.unwrap_or(&dummies.r32_zero),
            ];
            for (index, texture) in textures.iter().enumerate() {
                let view = SrvViewDescription::for_texture(texture.description(), 0, 1)?;
                writer.write_texture_srv(pipeline.srv_slot(set, index as u32), texture, &view)?;
            }
            // t5..t9 are the oracle's LabPBR structured buffers, one SRV each.
            let buffers: [(&Buffer, u32, u32); 5] = [
                (&material_buffers.table, 16, material_rows.max(1)),
                (
                    &material_buffers.table_hash,
                    16,
                    material_buffers.table_hash_slots.max(1),
                ),
                (
                    &material_buffers.grids,
                    4,
                    material_buffers.grid_cells.max(1),
                ),
                (
                    &material_buffers.section_hash,
                    16,
                    material_buffers.section_hash_slots.max(1),
                ),
                (
                    &material_buffers.flags,
                    4,
                    material_buffers.flag_count.max(1),
                ),
            ];
            for (offset, (buffer, stride, elements)) in buffers.iter().enumerate() {
                let view = SrvViewDescription::for_structured_buffer(
                    StrideBytes::new(*stride)?,
                    0,
                    u64::from(*elements) * u64::from(*stride),
                )?;
                writer.write_buffer_srv(
                    pipeline.srv_slot(set, 5 + offset as u32),
                    buffer,
                    &view,
                )?;
            }
            for (index, texture) in slot.uavs().iter().enumerate() {
                let view = UavViewDescription::for_texture(texture.description(), 0)?;
                writer.write_texture_uav(pipeline.uav_slot(set, index as u32), texture, &view)?;
            }
        }

        for texture in [
            inputs.depth,
            inputs.motion,
            inputs.visibility,
            inputs.colour,
            inputs.water_mask,
        ]
        .into_iter()
        .flatten()
        {
            context.transition_texture(texture, ResourceUse::ShaderRead)?;
        }
        for texture in [&dummies.r32_zero, &dummies.rgba_zero, &dummies.rgba_grey] {
            context.transition_texture(texture, ResourceUse::ShaderRead)?;
        }
        for texture in slot.uavs() {
            context.transition_texture(texture, ResourceUse::UnorderedAccess)?;
        }

        let sun = camera.sun_towards();
        let mut constants = GbufConstants::zeroed();
        constants.set_matrices(
            &camera.inv_view_proj,
            &camera.view_proj,
            &camera.prev_view_proj,
        );
        constants.set_camera_position(camera.position);
        constants.set_sun(sun, self.config.sun_strength);
        constants.set_size(width, height);
        constants.set_frame(
            u32::try_from(self.frames).unwrap_or(u32::MAX),
            inputs.depth.is_some(),
        );
        constants.set_sources(inputs.water_mask.is_some(), inputs.visibility.is_some());
        constants.set_materials(material_rows, table_hash_slots, section_hash_slots);
        compute::dispatch(context, pipeline, set, &constants.words, width, height)?;

        // Leave every output where the guide contract says consumers find it. The transition is a
        // full barrier, so the UAV writes are visible to the hand denoiser's SRV reads next.
        for texture in slot.uavs() {
            context.transition_texture(texture, ResourceUse::ShaderRead)?;
        }

        self.width = width;
        self.height = height;
        self.current_slot = set;
        self.frames += 1;
        self.frames_since_enable += 1;
        self.last_sun = sun;
        self.last_sun_strength = self.config.sun_strength;
        self.last_depth_real = inputs.depth.is_some();
        self.last_motion_real = inputs.motion.is_some();
        self.last_water_real = inputs.water_mask.is_some();
        // Report LabPBR as REAL only when the shader's full lookup can run (table + hashes).
        let labpbr_usable = material_rows > 0 && table_hash_slots > 0 && section_hash_slots > 0;
        self.last_material_rows = if labpbr_usable { material_rows } else { 0 };
        self.last_glass_rows = if labpbr_usable { glass_rows } else { 0 };
        self.status = "gbuffer: ready".to_owned();
        counter!("rt.gbuffer.frames").inc();
        if self.frames == 1 {
            let (depth, motion, water) = inputs.provenance();
            evidence(format!(
                "gbuffer: first frame built {width}x{height} colour={} visibility={} water={} \
                 depth={depth} motion={motion} | {}",
                if inputs.colour.is_some() {
                    "REAL"
                } else {
                    "MISSING"
                },
                if inputs.visibility.is_some() {
                    "REAL"
                } else {
                    "MISSING"
                },
                water,
                self.provenance_line(),
            ));
        } else if self.frames % 600 == 0 {
            evidence(format!(
                "gbuffer ok #{}: {width}x{height} slot={} depth={} motion={} water={}",
                self.frames,
                set,
                if self.last_depth_real {
                    "REAL"
                } else {
                    "MISSING"
                },
                if self.last_motion_real {
                    "REAL"
                } else {
                    "MISSING"
                },
                if self.last_water_real {
                    "REAL"
                } else {
                    "absent"
                },
            ));
        }
        Ok(set)
    }

    fn ensure_pipeline(&mut self, device: &Device) -> Result<(), DxrError> {
        if self.pipeline.is_some() {
            return Ok(());
        }
        match ComputePipeline::create(
            device,
            ShaderId::RtGbuffer,
            SRV_COUNT,
            UAV_COUNT,
            CONSTANT_DWORDS as u32,
        ) {
            Ok(pipeline) => {
                self.pipeline = Some(pipeline);
                Ok(())
            }
            Err(error) => {
                self.failures += 1;
                Err(error)
            }
        }
    }

    fn ensure_resources(
        &mut self,
        device: &Device,
        width: u32,
        height: u32,
    ) -> Result<(), DxrError> {
        if self.width == width && self.height == height && self.slots.len() == RING_SLOTS as usize {
            return Ok(());
        }
        // Drop the old ring before allocating the new one: a resize can change the footprint and
        // the old textures must not be bound while the new ones are created. The oracle waits the
        // device first (`rt_gbuffer.cpp:604-608`); a resize is rare, a use-after-free is not.
        if self.width != 0 {
            device.wait_idle(None)?;
        }
        self.slots.clear();
        for _ in 0..RING_SLOTS {
            match GuideSlot::create(device, width, height) {
                Ok(slot) => self.slots.push(slot),
                Err(error) => {
                    self.slots.clear();
                    self.failures += 1;
                    return Err(error);
                }
            }
        }
        self.width = width;
        self.height = height;
        self.current_slot = 0;
        evidence(format!(
            "gbuffer: guide ring allocated {width}x{height} slots={RING_SLOTS} \
             normals/diffuse/specular/motion=RGBA16F linDepth/hitCount=R32F"
        ));
        Ok(())
    }

    fn ensure_dummies(
        &mut self,
        device: &Device,
        context: &mut CommandContext,
    ) -> Result<(), DxrError> {
        if self.dummies.is_none() {
            self.dummies = Some(Dummies::create(device)?);
        }
        if let Some(dummies) = self.dummies.as_mut() {
            dummies.initialize(device, context)?;
        }
        Ok(())
    }
}

/// Decode the guide's octahedral normal (`[0,1]` RG -> unit vector), matching the HLSL.
pub fn octa_decode(uv: [f32; 2]) -> [f32; 3] {
    let mut x = uv[0] * 2.0 - 1.0;
    let mut y = uv[1] * 2.0 - 1.0;
    let z = 1.0 - x.abs() - y.abs();
    if z < 0.0 {
        let old_x = x;
        x = (1.0 - y.abs()) * sign_not_zero(old_x);
        y = (1.0 - old_x.abs()) * sign_not_zero(y);
    }
    let length = (x * x + y * y + z * z).sqrt();
    if length < 1e-8 {
        return [0.0, 0.0, 1.0];
    }
    [x / length, y / length, z / length]
}

/// Encode a world normal into the guide's octahedral `[0,1]` UV (the HLSL's `OctEncode`).
pub fn octa_encode(normal: [f32; 3]) -> [f32; 2] {
    let denominator = normal[0].abs() + normal[1].abs() + normal[2].abs();
    let scale = denominator.max(1e-8);
    let p = [normal[0] / scale, normal[1] / scale];
    let encoded = if normal[2] >= 0.0 {
        p
    } else {
        [
            (1.0 - p[1].abs()) * sign_not_zero(p[0]),
            (1.0 - p[0].abs()) * sign_not_zero(p[1]),
        ]
    };
    [encoded[0] * 0.5 + 0.5, encoded[1] * 0.5 + 0.5]
}

/// The reference octahedral encoder's `SignNotZero`: `+1` for zero and positive, `-1` otherwise.
///
/// Plain HLSL `sign` returns `0` at an exactly-zero component, which collapses axis-aligned floor
/// and ceiling normals onto the wrong octant; both the G-buffer encoder and the denoiser decoder
/// are written with `SignNotZero` for exactly that reason.
fn sign_not_zero(value: f32) -> f32 {
    if value >= 0.0 { 1.0 } else { -1.0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_guide_layout_has_named_slots_and_no_base_offset_collision() {
        assert_eq!(LAYOUT.srv.len(), SRV_COUNT as usize);
        assert_eq!(LAYOUT.uav.len(), UAV_COUNT as usize);
        for (index, slot) in LAYOUT.srv.iter().enumerate() {
            assert_eq!(*slot as usize, index, "SRV slot order");
        }
        for (index, slot) in LAYOUT.uav.iter().enumerate() {
            assert_eq!(*slot as usize, index, "UAV slot order");
        }
        // The UAV table starts at its own offset 0, so a UAV can never alias an SRV slot.
        assert_ne!(GbufUav::Normals as u32, GbufSrv::Depth as u32 + SRV_COUNT);
        assert_eq!(SRV_COUNT + UAV_COUNT, 16, "two tables of 10 + 6");
        assert_eq!(RING_SLOTS, 3);
    }

    #[test]
    fn the_constants_block_is_56_dwords() {
        let constants = GbufConstants::zeroed();
        assert_eq!(constants.words.len(), CONSTANT_DWORDS);
        assert_eq!(CONSTANT_DWORDS * 4, 224, "56 DWORDs = 224 B");
        assert_eq!(std::mem::size_of::<GbufConstants>(), 56 * 4);
    }

    #[test]
    fn the_constant_setters_land_on_the_shader_offsets() {
        let mut constants = GbufConstants::zeroed();
        let identity: [f32; 16] = [
            1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
        ];
        let mut previous: [f32; 16] = [0.0; 16];
        for (index, value) in previous.iter_mut().enumerate() {
            *value = index as f32;
        }
        constants.set_matrices(&identity, &identity, &previous);
        constants.set_camera_position([1.0, 2.0, 3.0]);
        constants.set_sun([0.0, 1.0, 0.0], 0.85);
        constants.set_size(857, 482);
        constants.set_frame(7, true);
        constants.set_sources(true, false);
        constants.set_materials(12, 2048, 4096);
        assert_eq!(f32::from_bits(constants.words[0]), 1.0);
        assert_eq!(f32::from_bits(constants.words[16]), 1.0);
        assert_eq!(f32::from_bits(constants.words[32]), 1.0);
        assert_eq!(f32::from_bits(constants.words[34]), 3.0);
        assert_eq!(f32::from_bits(constants.words[35]), 1.0, "CameraPos.w");
        assert_eq!(f32::from_bits(constants.words[37]), 1.0, "sun y");
        assert_eq!(f32::from_bits(constants.words[39]), 0.85, "sun strength");
        assert_eq!(f32::from_bits(constants.words[40]), 857.0);
        assert_eq!(f32::from_bits(constants.words[43]), 1.0 / 482.0);
        assert_eq!(f32::from_bits(constants.words[44]), 7.0, "frame");
        assert_eq!(f32::from_bits(constants.words[45]), 1.0, "depth real");
        assert_eq!(f32::from_bits(constants.words[46]), 1.0, "water real");
        assert_eq!(
            f32::from_bits(constants.words[47]),
            0.0,
            "visibility missing"
        );
        assert_eq!(constants.words[48], 12, "material rows");
        assert_eq!(constants.words[49], 2048, "table hash slots");
        assert_eq!(constants.words[50], 4096, "section hash slots");
        assert_eq!(constants.words[51], 0, "material pad");
        // PrevW = floats 12..15 of prevViewProj (the oracle's `cam.prevViewProj + 12`).
        for index in 0..4 {
            assert_eq!(
                f32::from_bits(constants.words[52 + index]),
                12.0 + index as f32,
                "PrevW"
            );
        }
    }

    #[test]
    fn the_no_surface_classification_is_the_shared_sky_depth_rule() {
        // Exact-GF sky clear, the measured 26.4 far-plane band, and cloud/far texels: no surface.
        assert!(is_no_surface_depth(0.0));
        assert!(is_no_surface_depth(SkyDepth::MEASURED_FAR_SKY));
        assert!(is_no_surface_depth(1.569e-4), "cloud band");
        assert!(
            is_no_surface_depth(SkyDepth::FAR_EPSILON),
            "boundary is inclusive"
        );
        // Real geometry: 2.5e-3 reversed-Z is ~20 blocks (beyond ~167 blocks is inside the band by
        // design, the NRC rule's documented acceptance).
        assert!(!is_no_surface_depth(2.5e-3));
        assert!(!is_no_surface_depth(0.5));
        // `is_sky` rejects what cannot be a reversed-Z surface depth.
        assert!(!is_no_surface_depth(-1.0));
        assert!(!is_no_surface_depth(f32::NAN));
        assert!(!is_no_surface_depth(f32::INFINITY));
        assert_eq!(NO_SURFACE_DEPTH_EPSILON, 3.0e-4);
    }

    #[test]
    fn the_hlsl_declares_the_named_tables_and_all_six_outputs() {
        let source = redstone_shaders::source(redstone_shaders::ShaderId::RtGbuffer);
        for needle in [
            "DepthTex : register(t0)",
            "MotionTex : register(t1)",
            "VisibilityTex : register(t2)",
            "ColourTex : register(t3)",
            "WaterTex : register(t4)",
            "MaterialTable : register(t5)",
            "MaterialTableHash : register(t6)",
            "MaterialGrids : register(t7)",
            "MaterialSectionHash : register(t8)",
            "MaterialFlags : register(t9)",
            "NormalsOut : register(u0)",
            "DiffuseOut : register(u1)",
            "SpecularOut : register(u2)",
            "LinearDepthOut : register(u3)",
            "MotionOut : register(u4)",
            "HitCountOut : register(u5)",
            "register(b0)",
            "numthreads(8, 8, 1)",
        ] {
            assert!(source.contains(needle), "missing {needle}");
        }
        // The no-surface rule is the shared `SkyDepth::FAR_EPSILON` (3e-4), not 1e-6: sky, the
        // 26.4 far-plane band and cloud/transparent texels all get the 0 sentinel.
        assert!(source.contains("GBUF_SKY_EPS 3e-4"));
        assert!(source.contains("(depth >= 0.0) && (depth <= GBUF_SKY_EPS)"));
        assert!(source.contains("LinearDepthOut[id.xy] = 0.0"));
        // The motion guide's B channel is the FFX contract (Previous - Current linear depth).
        assert!(source.contains("float4 PrevW;"));
        assert!(source.contains("dot(PrevW, float4(P, 1.0))"));
        assert!(source.contains("prevLinearDepth - linearDepth"));
        // The LabPBR lookup is guarded exactly like the oracle's `gMaterialRows == 0` path.
        assert!(
            source.contains("materialRows > 0u && tableHashSlots > 0u && sectionHashSlots > 0u")
        );
        assert!(source.contains("MaterialGrids[(uint)gridIndex * 4096u + cell]"));
        // AMD's material-type encoding is the normalized fraction id/3 (denoising.md 5.4), not
        // the oracle's raw id. Water stays class 2, foliage is the LabPBR leaves flag (class 1),
        // and an unknown/opaque pixel keeps the existing class 0.
        assert!(source.contains("#define GBUF_MATERIAL_DEFAULT 0.0"));
        assert!(source.contains("#define GBUF_MATERIAL_FOLIAGE (1.0 / 3.0)"));
        assert!(source.contains("#define GBUF_MATERIAL_WATER (2.0 / 3.0)"));
        assert!(source.contains("#define GBUF_MATERIAL_FLAG_FOLIAGE 8u"));
        assert!(source.contains("uint materialId = 0u;"));
        assert!(source.contains("MaterialFlags[hashEntry.y] & GBUF_MATERIAL_FLAG_FOLIAGE"));
        assert!(source.contains("if (isWater) materialId = 2u;"));
        assert!(source.contains("materialId == 2u ? GBUF_MATERIAL_WATER"));
    }

    #[test]
    fn material_types_are_the_normalized_denoiser_contract_ids() {
        assert_eq!(MATERIAL_TYPE_DEFAULT, 0.0);
        assert_eq!(MATERIAL_TYPE_FOLIAGE, 1.0 / 3.0);
        assert_eq!(MATERIAL_TYPE_WATER, 2.0 / 3.0);
        assert_eq!(
            GbufferConfig::default().water_material_type,
            MATERIAL_TYPE_WATER,
            "the config mirrors the shader's water fraction"
        );
        // Valid guide values, including the two values an RGBA16F guide actually reads back.
        assert_eq!(material_type_id(MATERIAL_TYPE_DEFAULT), 0);
        assert_eq!(material_type_id(MATERIAL_TYPE_FOLIAGE), 1);
        assert_eq!(material_type_id(MATERIAL_TYPE_WATER), 2);
        assert_eq!(material_type_id(0.333_251_95), 1, "1/3 through RGBA16F");
        assert_eq!(material_type_id(0.666_992_2), 2, "2/3 through RGBA16F");
        // The oracle's old raw id stays readable, and a missing/unknown value stays class 0.
        assert_eq!(material_type_id(2.0), 2, "legacy raw water id");
        assert_eq!(material_type_id(f32::NAN), 0);
        assert_eq!(material_type_id(-1.0), 0);
    }

    #[test]
    fn the_foliage_flag_matches_the_java_material_table() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(3)
            .expect("crate lives at renderer/crates/rt")
            .join("java-mod/src/main/java/com/xgdt/dx12/dx12/BlockMaterialLibrary.java");
        let java = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
        assert!(
            java.contains("private static final int FLAG_FOLIAGE = 8;"),
            "the Java flag bit moved; update the shared shader contract"
        );
        assert!(
            java.contains("blockKey.contains(\"leaves\")"),
            "foliage classification must come from the block-id table, not depth"
        );
        let hlsl = redstone_shaders::source(redstone_shaders::ShaderId::RtGbuffer);
        assert!(hlsl.contains("#define GBUF_MATERIAL_FLAG_FOLIAGE 8u"));
    }

    #[test]
    fn the_hlsl_cbuffer_matches_the_rust_constant_order() {
        let source = redstone_shaders::source(redstone_shaders::ShaderId::RtGbuffer);
        let order = [
            "float4x4 InvVP;",
            "float4x4 CurVP;",
            "float4 CameraPos;",
            "float4 Sun;",
            "float4 Size;",
            "float4 Flags;",
            "uint materialRows;",
            "uint tableHashSlots;",
            "uint sectionHashSlots;",
            "uint materialPad;",
            "float4 PrevW;",
        ];
        let mut offset = 0;
        for declaration in order {
            let position = source
                .find(declaration)
                .unwrap_or_else(|| panic!("HLSL is missing {declaration}"));
            assert!(
                position > offset,
                "{declaration} is out of the documented constant order"
            );
            offset = position;
        }
        // 16 + 16 + 4 + 4 + 4 + 4 + 4 + 4 = 56 DWORDs; the Rust setters use exactly these offsets.
        assert_eq!(16 + 16 + 4 * 4 + 4 + 4, CONSTANT_DWORDS);
    }

    #[test]
    fn the_java_camera_block_layout_matches_the_parser() {
        // The Java half of the contract is the authority: read the layout the driver writes.
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(3)
            .expect("crate lives at renderer/crates/rt")
            .join("java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12RtShadowDriver.java");
        let source = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
        assert!(
            source.contains("private final float[] cameraBlock = new float[86];"),
            "the camera block size changed"
        );
        let order = [
            "viewProj.get(m, o); o += 16;",
            "invViewProj.get(m, o); o += 16;",
            "this.prevViewProj.get(m, o); o += 16;",
            "view.get(m, o); o += 16;",
            "projection.get(m, o); o += 16;",
            "m[o++] = camX;",
            "m[o++] = camY;",
            "m[o++] = camZ;",
            "m[o++] = (float) (-sx / len);",
            "m[o++] = (float) (-sy / len);",
        ];
        let mut offset = 0;
        for marker in order {
            let position = source
                .find(marker)
                .unwrap_or_else(|| panic!("Dx12RtShadowDriver no longer writes {marker:?}"));
            assert!(position > offset, "{marker:?} is out of order");
            offset = position;
        }
        // The final float is the light z component with an explicit 0 (the sun is planar).
        let tail = source
            .find("m[o] = 0.0f;")
            .expect("the light direction z write is missing");
        assert!(tail > offset);
    }

    #[test]
    fn the_camera_block_parses_into_the_documented_slots() {
        let mut floats = [0.0f32; CAMERA_BLOCK_FLOATS];
        for (index, value) in floats.iter_mut().enumerate() {
            *value = index as f32;
        }
        let block = CameraBlock::parse(&floats).expect("finite block parses");
        assert_eq!(block.view_proj[0], 0.0);
        assert_eq!(block.view_proj[15], 15.0);
        assert_eq!(block.inv_view_proj[0], 16.0);
        assert_eq!(block.inv_view_proj[15], 31.0);
        assert_eq!(block.prev_view_proj[0], 32.0);
        assert_eq!(block.view[0], 48.0);
        assert_eq!(block.projection[0], 64.0);
        assert_eq!(block.position, [80.0, 81.0, 82.0]);
        assert_eq!(block.light_direction, [83.0, 84.0, 85.0]);
        // The shader wants towards-the-sun, i.e. the negated light->target direction.
        let sun = block.sun_towards();
        let expected = [
            -83.0f32 / (83.0f32 * 83.0 + 84.0 * 84.0 + 85.0 * 85.0).sqrt(),
            -84.0f32 / (83.0f32 * 83.0 + 84.0 * 84.0 + 85.0 * 85.0).sqrt(),
            -85.0f32 / (83.0f32 * 83.0 + 84.0 * 84.0 + 85.0 * 85.0).sqrt(),
        ];
        for (actual, expected) in sun.iter().zip(expected) {
            assert!((actual - expected).abs() < 1e-6);
        }
        assert!(CameraBlock::parse(&[0.0; 85]).is_err(), "short block");
        let mut nan = floats;
        nan[20] = f32::NAN;
        assert!(CameraBlock::parse(&nan).is_err(), "non-finite matrix");
    }

    #[test]
    fn the_enable_latch_resets_the_readback_cycle() {
        let mut runtime = GbufferRuntime::new();
        assert!(!runtime.enabled());
        assert!(!runtime.ready());
        assert!(runtime.set_enabled(true));
        assert!(runtime.enabled());
        assert!(!runtime.set_enabled(true), "same value is a no-op");
        assert!(!runtime.readback_due(), "no frame built yet");
        runtime.frames = 5;
        runtime.frames_since_enable = GUIDE_READBACK_MIN_FRAMES - 1;
        runtime.width = 64;
        runtime.height = 64;
        // `ready` requires a full ring; fake only what the gate reads.
        runtime.slots = Vec::new();
        assert!(!runtime.readback_due(), "no ring");
    }

    #[test]
    fn octa_round_trips_through_the_guide_encoding() {
        for normal in [
            [0.0, 1.0, 0.0],
            [0.0, 0.0, 1.0],
            [0.577_350_26, 0.577_350_26, 0.577_350_26],
            [-0.6, 0.0, -0.8],
        ] {
            let encoded = octa_encode(normal);
            assert!(
                (0.0..=1.0).contains(&encoded[0]) && (0.0..=1.0).contains(&encoded[1]),
                "encoding out of range: {encoded:?}"
            );
            let decoded = octa_decode(encoded);
            for (actual, expected) in decoded.iter().zip(normal) {
                assert!(
                    (actual - expected).abs() < 1e-4,
                    "octa round trip {normal:?} -> {decoded:?}"
                );
            }
        }
    }
}
