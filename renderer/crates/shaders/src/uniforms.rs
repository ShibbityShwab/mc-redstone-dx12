//! The shared `ShaderPackUniforms` layout (`b0`) and the RT uniform-ring contract (W4.2).
//!
//! The shader-pack renderer and the RT driver write **one** byte layout; the HLSL cbuffer
//! declarations are a prefix of it. Keeping the layout in one Rust type with size/offset tests is
//! what `PORTING-MANIFEST-rt.md` §6 requires: the C++ tree duplicated the offsets in three places
//! (the Java header, the mask's 336-byte prefix, radiance's 512-byte extension), which is how a
//! field slipped by one float4 during earlier work.
//!
//! # Layout (512 bytes)
//!
//! ```text
//!  0 Viewport           16 Time              32 CameraPosition    48 SunDirection
//! 64 PassParams         80 Sky               96 SkyColor         112 SunsetColor
//! 128 Misc             144 InvViewProj (4x4) 208 ViewRotation (4x4)
//! 272 Options[6]      368 ViewProj (4x4)    432 PrevViewProj (4x4) 496 PrevCameraPosition
//! ```
//!
//! The authored sun-cone mask declares its cbuffer only through `Options[3]`, i.e. it reads a
//! **336-byte prefix** ([`MASK_PREFIX_BYTES`]); radiance/reflections use all 512 bytes.
//!
//! # Ring
//!
//! Java (and the oracle) bind the uniform CBV as `buffer GPUVirtualAddress + offset`, where the
//! offset is `frameIndex % 3 * 1024` ([`UNIFORM_FRAMES`], [`UNIFORM_SLOT_BYTES`]). The constants
//! live here so the native side never re-derives them from a magic number.
//!
//! # Matrix convention
//!
//! `InvViewProj` is JOML column-major, i.e. the stored logical matrix `A` satisfies
//! `p = A * v`; the HLSL must use `mul(A, v)` (the mask's `WorldFromDepth` does). [`FrameUniforms`]
//! stores the same word order the Java `ByteBuffer.putFloat` calls produce, so a Rust caller
//! filling it for a probe/test produces the bytes the game produces.

/// Bytes per uniform ring slot (`Dx12ShaderPackRenderer.UNIFORM_SLOT`).
pub const UNIFORM_SLOT_BYTES: u32 = 1024;

/// Slots in the per-frame uniform ring (`Dx12ShaderPackRenderer.UNIFORM_FRAMES`).
pub const UNIFORM_FRAMES: u32 = 3;

/// The mask's cbuffer prefix (`Options[4]` inclusive).
pub const MASK_PREFIX_BYTES: usize = 336;

/// The full `ShaderPackUniforms` block (`Options[6]` + the ext block).
pub const FRAME_UNIFORM_BYTES: usize = 512;

/// Floats in the full block.
pub const FRAME_UNIFORM_FLOATS: usize = FRAME_UNIFORM_BYTES / 4;

macro_rules! word_offset {
    ($($name:ident = $value:expr;)*) => {
        $(
            #[doc = concat!("Word offset of `", stringify!($name), "`.")]
            pub const $name: usize = $value;
        )*
    };
}

word_offset! {
    VIEWPORT_WORD = 0;
    TIME_WORD = 4;
    CAMERA_POSITION_WORD = 8;
    SUN_DIRECTION_WORD = 12;
    PASS_PARAMS_WORD = 16;
    SKY_WORD = 20;
    SKY_COLOR_WORD = 24;
    SUNSET_COLOR_WORD = 28;
    MISC_WORD = 32;
    INV_VIEW_PROJ_WORD = 36;
    VIEW_ROTATION_WORD = 52;
    OPTIONS_WORD = 68;
    VIEW_PROJ_WORD = 92;
    PREV_VIEW_PROJ_WORD = 108;
    PREV_CAMERA_POSITION_WORD = 124;
}

macro_rules! byte_offset {
    ($($name:ident = $value:expr;)*) => {
        $(
            #[doc = concat!("Byte offset of `", stringify!($name), "`.")]
            pub const $name: usize = $value;
        )*
    };
}

byte_offset! {
    VIEWPORT_BYTES = 0;
    TIME_BYTES = 16;
    CAMERA_POSITION_BYTES = 32;
    SUN_DIRECTION_BYTES = 48;
    PASS_PARAMS_BYTES = 64;
    SKY_BYTES = 80;
    SKY_COLOR_BYTES = 96;
    SUNSET_COLOR_BYTES = 112;
    MISC_BYTES = 128;
    INV_VIEW_PROJ_BYTES = 144;
    VIEW_ROTATION_BYTES = 208;
    OPTIONS_BYTES = 272;
    VIEW_PROJ_BYTES = 368;
    PREV_VIEW_PROJ_BYTES = 432;
    PREV_CAMERA_POSITION_BYTES = 496;
}

/// `Options[3]` starts here; the mask's declared cbuffer ends at [`MASK_PREFIX_BYTES`].
pub const OPTIONS_3_BYTES: usize = 320;

/// One `float4`-aligned uniform field.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Float4(pub [f32; 4]);

impl Float4 {
    /// All zeros.
    pub const ZERO: Self = Self([0.0; 4]);
}

impl From<[f32; 4]> for Float4 {
    fn from(value: [f32; 4]) -> Self {
        Self(value)
    }
}

/// A 4×4 matrix in the JOML column-major word order the shaders multiply with `mul(A, v)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Float4x4(pub [f32; 16]);

impl Float4x4 {
    /// The identity matrix.
    pub const IDENTITY: Self = Self([
        1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
    ]);
}

/// The `b0` uniform block, field for field in the Java `UNIFORM_HEADER` order.
///
/// Only the fields the RT passes read are settable through named helpers, but every field exists
/// so the offsets cannot drift: a probe that fills only the mask prefix still produces exactly the
/// byte offsets the game's `ByteBuffer` writes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameUniforms {
    /// `Viewport`: `xy = width/height`, `zw = 1/width/height`.
    pub viewport: Float4,
    /// `Time`: `x = seconds`, `y = frame index`, `z = dt`, `w = world seconds`.
    pub time: Float4,
    /// `CameraPosition`: `xyz = camera world position`, `w = 1`.
    pub camera_position: Float4,
    /// `SunDirection`: `xyz = direction towards the sun`, `w = sun elevation`.
    pub sun_direction: Float4,
    /// `PassParams`: `x = shadow strength`, `y = max ray length`, `z = normal offset`.
    pub pass_params: Float4,
    /// `Sky`: `x = sun angle (rad)`, ...
    pub sky: Float4,
    /// `SkyColor`.
    pub sky_color: Float4,
    /// `SunsetColor`.
    pub sunset_color: Float4,
    /// `Misc`: `x = view distance`, ..., the RT mask uses none of it.
    pub misc: Float4,
    /// `InvViewProj`: NDC → camera-relative world (column-major, `mul(A, v)`).
    pub inv_view_proj: Float4x4,
    /// `ViewRotation`: world → camera rotation.
    pub view_rotation: Float4x4,
    /// `Options[6]`.
    pub options: [[f32; 4]; 6],
    /// `ViewProj`: projection * view rotation.
    pub view_proj: Float4x4,
    /// `PrevViewProj`.
    pub prev_view_proj: Float4x4,
    /// `PrevCameraPosition`.
    pub prev_camera_position: Float4,
}

impl Default for FrameUniforms {
    fn default() -> Self {
        Self::zeroed()
    }
}

impl FrameUniforms {
    /// Every field zero (a caller fills the fields it reads; Java's driver also zeroes the
    /// unused gap so a stale ring slot cannot leak into a later frame).
    pub const fn zeroed() -> Self {
        Self {
            viewport: Float4::ZERO,
            time: Float4::ZERO,
            camera_position: Float4::ZERO,
            sun_direction: Float4::ZERO,
            pass_params: Float4::ZERO,
            sky: Float4::ZERO,
            sky_color: Float4::ZERO,
            sunset_color: Float4::ZERO,
            misc: Float4::ZERO,
            inv_view_proj: Float4x4::IDENTITY,
            view_rotation: Float4x4::IDENTITY,
            options: [[0.0; 4]; 6],
            view_proj: Float4x4::IDENTITY,
            prev_view_proj: Float4x4::IDENTITY,
            prev_camera_position: Float4::ZERO,
        }
    }

    /// `Viewport = (width, height, 1/width, 1/height)`.
    pub fn set_viewport(&mut self, width: u32, height: u32) {
        let w = width.max(1) as f32;
        let h = height.max(1) as f32;
        self.viewport = Float4([w, h, 1.0 / w, 1.0 / h]);
    }

    /// `Time = (seconds, frame index, dt, world seconds)`.
    pub fn set_time(&mut self, seconds: f32, frame: f32, dt: f32, world_seconds: f32) {
        self.time = Float4([seconds, frame, dt, world_seconds]);
    }

    /// `CameraPosition = (x, y, z, 1)`.
    pub fn set_camera(&mut self, position: [f32; 3]) {
        self.camera_position = Float4([position[0], position[1], position[2], 1.0]);
    }

    /// `SunDirection = (x, y, z, y)` — the oracle writes the elevation in `w`.
    pub fn set_sun_direction(&mut self, direction: [f32; 3]) {
        self.sun_direction = Float4([direction[0], direction[1], direction[2], direction[1]]);
    }

    /// `PassParams = (shadow strength, max ray length, normal offset, blend)`.
    pub fn set_pass_params(&mut self, strength: f32, max_distance: f32, normal_offset: f32) {
        self.pass_params = Float4([strength, max_distance, normal_offset, 0.0]);
    }

    /// `PassParams.w = block-light count` (the radiance pass's stale-index guard).
    ///
    /// The Java driver writes this from `dx12RtxLightsCount`; the GPU probe sets it directly.
    pub fn set_light_count(&mut self, count: u32) {
        self.pass_params.0[3] = count as f32;
    }

    /// `Sky.x = sun angle` (radians), the rest zero.
    pub fn set_sun_angle_radians(&mut self, radians: f32) {
        self.sky = Float4([radians, 0.0, 0.0, 0.0]);
    }

    /// The bytes the GPU reads, in the shader's word order (little-endian words).
    #[must_use]
    pub fn to_bytes(&self) -> [u8; FRAME_UNIFORM_BYTES] {
        let mut words = [0f32; FRAME_UNIFORM_FLOATS];
        let mut push = |offset: usize, values: &[f32]| {
            words[offset..offset + values.len()].copy_from_slice(values);
        };
        push(VIEWPORT_WORD, &self.viewport.0);
        push(TIME_WORD, &self.time.0);
        push(CAMERA_POSITION_WORD, &self.camera_position.0);
        push(SUN_DIRECTION_WORD, &self.sun_direction.0);
        push(PASS_PARAMS_WORD, &self.pass_params.0);
        push(SKY_WORD, &self.sky.0);
        push(SKY_COLOR_WORD, &self.sky_color.0);
        push(SUNSET_COLOR_WORD, &self.sunset_color.0);
        push(MISC_WORD, &self.misc.0);
        push(INV_VIEW_PROJ_WORD, &self.inv_view_proj.0);
        push(VIEW_ROTATION_WORD, &self.view_rotation.0);
        for (index, option) in self.options.iter().enumerate() {
            push(OPTIONS_WORD + index * 4, option);
        }
        push(VIEW_PROJ_WORD, &self.view_proj.0);
        push(PREV_VIEW_PROJ_WORD, &self.prev_view_proj.0);
        push(PREV_CAMERA_POSITION_WORD, &self.prev_camera_position.0);
        let mut bytes = [0u8; FRAME_UNIFORM_BYTES];
        for (index, word) in words.iter().enumerate() {
            bytes[index * 4..index * 4 + 4].copy_from_slice(&word.to_le_bytes());
        }
        bytes
    }

    /// The mask's 336-byte cbuffer prefix (what a `b0` bind must cover for the sun-cone pass).
    #[must_use]
    pub fn mask_prefix(&self) -> [u8; MASK_PREFIX_BYTES] {
        let block = self.to_bytes();
        let mut prefix = [0u8; MASK_PREFIX_BYTES];
        prefix.copy_from_slice(&block[..MASK_PREFIX_BYTES]);
        prefix
    }

    /// Align a `uniformOffset` argument the way the oracle's ring does.
    ///
    /// The exported `uniformOffset` is a **byte** offset into the ring; Java passes
    /// `frameIndex % UNIFORM_FRAMES * UNIFORM_SLOT_BYTES`.
    pub const fn ring_offset(frame_index: u64) -> u32 {
        ((frame_index % UNIFORM_FRAMES as u64) as u32) * UNIFORM_SLOT_BYTES
    }

    /// The offset the shader pack's own writes start at, for a given ring index (0..3).
    pub const fn slot_offset(ring_index: u32) -> u32 {
        ring_index % UNIFORM_FRAMES * UNIFORM_SLOT_BYTES
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::mem::size_of;

    #[test]
    fn the_block_is_exactly_512_bytes_and_the_mask_prefix_336() {
        assert_eq!(FRAME_UNIFORM_BYTES, 512);
        assert_eq!(MASK_PREFIX_BYTES, 336);
        assert_eq!(FRAME_UNIFORM_FLOATS, 128);
        assert_eq!(size_of::<Float4>(), 16);
        assert_eq!(size_of::<Float4x4>(), 64);
        // The fields are not `#[repr(C)]`; the *byte mapping* is what is tested below. This
        // assertion pins that the struct's logical content is 128 words.
        let words = 9 * 4 + 2 * 16 + 6 * 4 + 2 * 16 + 4;
        assert_eq!(words * 4, FRAME_UNIFORM_BYTES);
    }

    #[test]
    fn offsets_match_the_java_uniform_header() {
        assert_eq!(VIEWPORT_BYTES, 0);
        assert_eq!(TIME_BYTES, 16);
        assert_eq!(CAMERA_POSITION_BYTES, 32);
        assert_eq!(SUN_DIRECTION_BYTES, 48);
        assert_eq!(PASS_PARAMS_BYTES, 64);
        assert_eq!(SKY_BYTES, 80);
        assert_eq!(SKY_COLOR_BYTES, 96);
        assert_eq!(SUNSET_COLOR_BYTES, 112);
        assert_eq!(MISC_BYTES, 128);
        assert_eq!(INV_VIEW_PROJ_BYTES, 144);
        assert_eq!(VIEW_ROTATION_BYTES, 208);
        assert_eq!(OPTIONS_BYTES, 272);
        assert_eq!(OPTIONS_3_BYTES, 320);
        assert_eq!(VIEW_PROJ_BYTES, 368);
        assert_eq!(PREV_VIEW_PROJ_BYTES, 432);
        assert_eq!(PREV_CAMERA_POSITION_BYTES, 496);
        // The word constants are the byte constants / 4.
        for (word, byte) in [
            (VIEWPORT_WORD, VIEWPORT_BYTES),
            (CAMERA_POSITION_WORD, CAMERA_POSITION_BYTES),
            (INV_VIEW_PROJ_WORD, INV_VIEW_PROJ_BYTES),
            (OPTIONS_WORD, OPTIONS_BYTES),
            (VIEW_PROJ_WORD, VIEW_PROJ_BYTES),
            (PREV_CAMERA_POSITION_WORD, PREV_CAMERA_POSITION_BYTES),
        ] {
            assert_eq!(word * 4, byte);
        }
    }

    #[test]
    fn setters_land_on_the_java_byte_offsets() {
        let mut uniforms = FrameUniforms::zeroed();
        uniforms.set_viewport(857, 482);
        uniforms.set_time(1.5, 42.0, 0.016, 3.0);
        uniforms.set_camera([10.0, 64.0, -20.0]);
        uniforms.set_sun_direction([0.2, 0.98, 0.0]);
        uniforms.set_pass_params(100.0, 96.0, 0.05);
        uniforms.set_sun_angle_radians(0.004_7);
        uniforms.inv_view_proj = Float4x4([7.0; 16]);
        let bytes = uniforms.to_bytes();
        let f32_at = |offset: usize| {
            let mut word = [0u8; 4];
            word.copy_from_slice(&bytes[offset..offset + 4]);
            f32::from_le_bytes(word)
        };
        assert_eq!(f32_at(VIEWPORT_BYTES), 857.0);
        assert_eq!(f32_at(TIME_BYTES + 4), 42.0);
        assert_eq!(f32_at(CAMERA_POSITION_BYTES), 10.0);
        assert_eq!(f32_at(CAMERA_POSITION_BYTES + 12), 1.0);
        assert_eq!(f32_at(SUN_DIRECTION_BYTES), 0.2);
        assert_eq!(f32_at(SUN_DIRECTION_BYTES + 12), 0.98);
        assert_eq!(f32_at(PASS_PARAMS_BYTES + 4), 96.0);
        assert_eq!(f32_at(SKY_BYTES), 0.004_7);
        assert_eq!(f32_at(INV_VIEW_PROJ_BYTES), 7.0);
        assert_eq!(f32_at(INV_VIEW_PROJ_BYTES + 60), 7.0);
        assert_eq!(f32_at(MASK_PREFIX_BYTES - 4), 0.0);
        let prefix = uniforms.mask_prefix();
        assert_eq!(prefix.len(), 336);
        assert_eq!(&prefix[..], &bytes[..MASK_PREFIX_BYTES]);
    }

    #[test]
    fn the_uniform_ring_matches_the_java_constants() {
        assert_eq!(UNIFORM_FRAMES, 3);
        assert_eq!(UNIFORM_SLOT_BYTES, 1024);
        assert_eq!(FrameUniforms::ring_offset(0), 0);
        assert_eq!(FrameUniforms::ring_offset(1), 1024);
        assert_eq!(FrameUniforms::ring_offset(2), 2048);
        assert_eq!(FrameUniforms::ring_offset(3), 0);
        assert_eq!(FrameUniforms::slot_offset(2), 2048);
        assert_eq!(FrameUniforms::slot_offset(7), 1024);
    }

    #[test]
    fn the_mask_reads_only_the_336_byte_prefix() {
        // The authored HLSL declares the cbuffer through Options[3]; reading anything past
        // `OPTIONS_3_BYTES` would be out of the declared range (HLSL would clamp), so the
        // prefix constants must cover every field the mask uses.
        for (name, offset) in [
            ("Viewport", VIEWPORT_BYTES),
            ("Time", TIME_BYTES),
            ("CameraPosition", CAMERA_POSITION_BYTES),
            ("SunDirection", SUN_DIRECTION_BYTES),
            ("PassParams", PASS_PARAMS_BYTES),
            ("Sky", SKY_BYTES),
            ("InvViewProj", INV_VIEW_PROJ_BYTES),
            ("ViewRotation", VIEW_ROTATION_BYTES),
            ("Options[3]", OPTIONS_3_BYTES),
        ] {
            assert!(
                offset + 16 <= MASK_PREFIX_BYTES,
                "{name} at {offset} escapes the prefix"
            );
        }
    }
}
