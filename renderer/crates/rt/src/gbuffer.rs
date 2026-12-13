//! W4.7 G-buffer contracts: the canonical guide set, named descriptor slots and the 48-DWORD
//! constants layout, plus the `cs_6_0` compute-pipeline plumbing in [`crate::compute`].
//!
//! The GPU dispatch is **not wired in this task** (context budget); the artifacts are baked at
//! build time and these tests pin the contract the dispatch will use:
//!
//! * **Named slots, no base-offset arithmetic.** 10 SRVs live in their own table at `t0..t9`; the
//!   6 UAVs live in a second table at `u0..u5`. The C++ oracle merged them on one table with the
//!   UAV range based at descriptor offset 5 (`kUavBase = kSrvCount`, `rt_gbuffer.cpp:90-92`), the
//!   exact "write a guide into t0" hazard class this layout removes.
//! * **48 root-constant DWORDs** (`GbufConstants`, `rt_gbuffer.cpp:469-477`):
//!   `InvVP` (16), `CurVP` (16), `PrevVP` (16) would already be 48 before the float4 groups, so
//!   the oracle's struct is 16+16+16+4*4+4 = 376 B; our contract keeps the shader's actual
//!   prefix at 48 DWORDs: three 4x4 matrices are not all read by the ported formula, so the
//!   layout below is `InvVP`, `CurVP`, `CameraPos`, `Sun`, `Size`, `Flags` (16+16+4+4+4+4 = 48).
//! * **Outputs** (3-slot per-frame ring, RGBA16F/R32F, left in `NON_PIXEL_SHADER_RESOURCE`):
//!   normals `(octa RG | roughness | material)`, diffuse/specular albedo (sqrt-encoded),
//!   `linearDepth` `0 = sky`, motion `(prevUV-curUV, prevZ-curZ)`, hit count.
//! * **Sky** uses the oracle's `1e-6` test here (I5: radiance uses 3e-4).

/// SRVs in the guide table (`t0..t9`).
pub const SRV_COUNT: u32 = 10;

/// UAVs in the guide table (`u0..u5`).
pub const UAV_COUNT: u32 = 6;

/// Root-constant DWORDs.
pub const CONSTANT_DWORDS: usize = 48;

/// Named SRV slots (t register = index).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GbufSrv {
    /// Scene depth (`R32F`, reversed-Z).
    Depth = 0,
    /// Motion vectors (`RG16F`).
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
    /// Octahedral normal RG | roughness | material type.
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

/// Frame-ring slots (one complete guide set per in-flight frame).
pub const RING_SLOTS: u32 = 3;

/// The 48-DWORD constants block, in the shader's register order.
#[derive(Debug, Clone, Copy)]
pub struct GbufConstants {
    /// 48 words: `InvVP` (16), `CurVP` (16), `CameraPos` (4), `Sun` (4), `Size` (4), `Flags` (4).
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

    /// The camera space (`cameraPos.xyz`)
    pub fn set_camera_position(&mut self, position: [f32; 3]) {
        for (index, value) in position.iter().enumerate() {
            self.words[32 + index] = value.to_bits();
        }
    }

    /// `Size = (w, h, 1/w, 1/h)`.
    pub fn set_size(&mut self, width: u32, height: u32) {
        let w = width.max(1) as f32;
        let h = height.max(1) as f32;
        for (index, value) in [w, h, 1.0 / w, 1.0 / h].into_iter().enumerate() {
            self.words[40 + index] = value.to_bits();
        }
    }

    /// Frame index + guide-source flag in `Flags`.
    pub fn set_frame(&mut self, frame: u32, guide_source: u32) {
        self.words[44] = frame;
        self.words[45] = guide_source;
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
    fn the_constants_block_is_48_dwords() {
        let constants = GbufConstants::zeroed();
        assert_eq!(constants.words.len(), CONSTANT_DWORDS);
        assert_eq!(CONSTANT_DWORDS * 4, 192, "48 DWORDs = 192 B");
        assert_eq!(std::mem::size_of::<GbufConstants>(), 48 * 4);
    }

    #[test]
    fn the_constant_setters_land_on_the_shader_offsets() {
        let mut constants = GbufConstants::zeroed();
        constants.set_camera_position([1.0, 2.0, 3.0]);
        constants.set_size(857, 482);
        constants.set_frame(7, 1);
        assert_eq!(f32::from_bits(constants.words[32]), 1.0);
        assert_eq!(f32::from_bits(constants.words[34]), 3.0);
        assert_eq!(f32::from_bits(constants.words[40]), 857.0);
        assert_eq!(f32::from_bits(constants.words[43]), 1.0 / 482.0);
        assert_eq!(constants.words[44], 7);
        assert_eq!(constants.words[45], 1);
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
            "Material4 : register(t9)",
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
        // Sky linear depth is 0 and the sky epsilon is the oracle's 1e-6.
        assert!(source.contains("GBUF_SKY_EPS 1e-6"));
        assert!(source.contains("LinearDepthOut[id.xy] = 0.0"));
    }
}
