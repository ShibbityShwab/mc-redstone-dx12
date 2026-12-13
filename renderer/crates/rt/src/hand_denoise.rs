//! W4.8 hand-denoiser contracts: the two-pass descriptor table, the 48-DWORD constants block and
//! the history/parity rules, plus the `cs_6_0` artifact plumbing.
//!
//! As with [`crate::gbuffer`], the GPU dispatch is **not wired in this task** (context budget);
//! the two HLSL passes are baked at build time ([`redstone_shaders::ShaderId::HandDenoiseSpatial`],
//! [`redstone_shaders::ShaderId::HandDenoiseTemporal`]) and the table/constant contract below is
//! pinned by tests:
//!
//! * **One 7-descriptor table, named slots.** Slots 0-4 are SRVs, 5-6 UAVs in the oracle
//!   (`rt_hand_denoise.cpp:53-56`). The port binds a 5-SRV table at offset 0 and a 2-UAV table at
//!   offset 0 of its own table, the same named-slot rule as the G-buffer (no `kUavInTable = 5`
//!   arithmetic).
//! * **48 root-constant DWORDs** (`HandConstants`, `rt_hand_denoise.cpp:570-578`):
//!   `InvVP` (16) + `CurVP` (16) + `CameraPos` (4) + `Size` (4) + `Filter` (4) + `Temporal` (4).
//! * **Two passes, one list**: spatial cross-bilateral (A) → UAV barrier → temporal reprojection
//!   with the 3x3 TAA clamp (B) → UAV barrier. Pass B reads A's result as `t0`; the history
//!   textures are swapped by parity and reset on the first frame/resize/manual reset/motion reset.
//! * **Guide fallback**: `Filter.w = 0` means "no G-buffer normals; use raw depth", the documented
//!   degradation. The guide must not be last frame's G-buffer (Java disables the G-buffer when the
//!   consumer disappears).

/// SRVs in the hand-denoiser table.
pub const SRV_COUNT: u32 = 5;

/// UAVs in the table.
pub const UAV_COUNT: u32 = 2;

/// Root-constant DWORDs.
pub const CONSTANT_DWORDS: usize = 48;

/// History textures (read/write pair; parity selects which is which).
pub const HISTORY_TEXTURES: usize = 2;

/// Named SRV slots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandSrv {
    /// Pass A: raw visibility RGBA16F. Pass B: the spatial result.
    Visibility = 0,
    /// Scene depth R32F.
    Depth = 1,
    /// G-buffer normals RGBA16F (fallback: raw depth).
    Guide = 2,
    /// Motion vectors RG2F (pass B; pass A may bind depth as a stand-in).
    Motion = 3,
    /// History (pass B; pass A may bind depth as a stand-in).
    History = 4,
}

/// Named UAV slots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandUav {
    /// Pass A: spatial result RGBA16F. Pass B: the final output.
    Output = 0,
    /// Pass B: the history write target.
    HistoryOut = 1,
}

/// 48-DWORD constants block.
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

    /// `Size = (w, h, 1/w, 1/h)` at words 32..36.
    pub fn set_size(&mut self, width: u32, height: u32) {
        let w = width.max(1) as f32;
        let h = height.max(1) as f32;
        for (index, value) in [w, h, 1.0 / w, 1.0 / h].into_iter().enumerate() {
            self.words[32 + index] = value.to_bits();
        }
    }

    /// `Filter = (radius, sigma, guide_scale, guide_source)` at words 36..40.
    pub fn set_filter(&mut self, radius: f32, sigma: f32, guide_scale: f32, use_normals: bool) {
        let values = [
            radius,
            sigma,
            guide_scale,
            if use_normals { 1.0 } else { 0.0 },
        ];
        for (index, value) in values.into_iter().enumerate() {
            self.words[36 + index] = value.to_bits();
        }
    }

    /// `Temporal = (blend, reset, motion_threshold, parity)` at words 40..44.
    pub fn set_temporal(&mut self, blend: f32, reset: bool, motion_threshold: f32, parity: u32) {
        self.words[40] = blend.to_bits();
        self.words[41] = u32::from(reset);
        self.words[42] = motion_threshold.to_bits();
        self.words[43] = parity;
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

    /// Force a reset on the next dispatch (manual reset / resize / motion-policy).
    pub fn request_reset(&mut self) {
        self.frames = 0;
        self.resets += 1;
    }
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
        let mut constants = HandConstants::zeroed();
        constants.set_size(857, 482);
        constants.set_filter(2.0, 0.12, 0.05, false);
        constants.set_temporal(0.85, true, 400.0, 1);
        assert_eq!(f32::from_bits(constants.words[32]), 857.0);
        assert_eq!(f32::from_bits(constants.words[35]), 1.0 / 482.0);
        assert_eq!(f32::from_bits(constants.words[36]), 2.0);
        assert_eq!(constants.words[39], 0, "depth-guide fallback");
        assert!((f32::from_bits(constants.words[40]) - 0.85).abs() < 1e-6);
        assert_eq!(constants.words[41], 1, "reset");
        assert_eq!(constants.words[43], 1, "parity");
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
        // The fallback is a shader flag, not a separate PSO.
        assert!(spatial.contains("Filter.w > 0.5"));
    }
}
