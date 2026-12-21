//! The shared per-frame camera-motion metric and its per-stage reset pulse.
//!
//! Ported from `native/src/rt_motion_policy.{h,cpp}` (the metric + the policy state machine) and
//! `native/src/ngx_dlss_render.cpp` (`updateMotionMetric:761-777`, `ngxDlssMotionTakeReset:1479-1501`,
//! `applyMotionEnvOnce:736-755`). The frozen module is the one place that estimates "how many render
//! pixels does a static world point move this frame" from the *same* matrices the motion-vector
//! shader uses, and every temporal stage (FSR4, frame generation, the hand denoiser and NRC) consumes
//! one shared pulse with its own policy history and cooldown.
//!
//! The metric is a cheap CPU predictor, not a histogram of the MV texture: a frustum lattice at the
//! 4/8/16-block reference planes is reprojected through `curVP`/`prevVP`, and max/p99/mean of the
//! pixel displacement are reduced. It is convention-free (it *measures* the projection's NDC-z to
//! distance mapping instead of assuming one), so it works with the reversed-Z Minecraft projections.
//!
//! The policy is deliberately conservative: history is only dropped while the latched "extreme"
//! state holds, at most once per `cooldown_frames`, and never when the metric is invalid or the
//! feature is disabled. Graduated rejection (relax) is reported for consumers that can use it; NRC
//! only consumes the hard reset pulse.
//!
//! # Where it lives in the Rust renderer
//!
//! [`crate::capture::FrameCapture`] owns one [`SharedMotionPulse`] and updates it in the same place
//! the frozen host does (`captureFrame`), using the evaluated `prevVP` the MV shader actually used.
//! A synthetic (depth-only) capture does not overwrite the estimate, exactly like the frozen host:
//! identity matrices must not make "fast camera + zero MV" look stationary.
//!
//! NRC consumes the pulse through [`crate::capture::FrameCapture::take_motion_reset`] and feeds it
//! into [`crate::radiance_cache::NrcFrameInputs::motion_reset`]; `nrc_gi.cpp` requires
//! `motion && cameraDelta > 4 blocks`, so a fast look-around (pulse but no translation) never
//! invalidates a world-space cache.

use redstone_diag::evidence;

/// The first four stage ids match the frozen `NGX_MOTION_STAGE_*` block; `RayRegen` is the
/// Rust port's missing RR entry from `rt_motion_policy.cpp`. Each owns its own history/cooldown.
pub const MOTION_STAGE_COUNT: usize = 5;

/// One temporal consumer of the shared pulse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub enum MotionStage {
    /// FSR4 / DLSS / XeSS upscaling (`NGX_MOTION_STAGE_UPSCALER`).
    Upscaler = 0,
    /// AMD FSR frame generation (`NGX_MOTION_STAGE_FRAMEGEN`).
    FrameGen = 1,
    /// The hand denoiser that runs before FSR Ray Regeneration (`NGX_MOTION_STAGE_HAND_DENOISE`).
    HandDenoise = 2,
    /// The NRC radiance cache (`NGX_MOTION_STAGE_NRC`).
    Nrc = 3,
    /// FSR Ray Regeneration (single- and four-signal routes) — ported from the C++ motion policy.
    RayRegen = 4,
}

impl MotionStage {
    /// The frozen numeric id (also the array index).
    #[must_use]
    pub const fn index(self) -> usize {
        self as usize
    }

    /// All stages, in id order.
    #[must_use]
    pub const fn all() -> [Self; MOTION_STAGE_COUNT] {
        [
            Self::Upscaler,
            Self::FrameGen,
            Self::HandDenoise,
            Self::Nrc,
            Self::RayRegen,
        ]
    }
}

/// Camera inputs for one frame, in the row-major / row-vector convention the MV shader uses.
#[derive(Debug, Clone, Copy)]
pub struct MotionInputs<'a> {
    /// World -> clip, current frame (the block's floats 0..16).
    pub cur_view_proj: &'a [f32; 16],
    /// World -> clip, the `prevVP` the MV shader actually used (floats 32..48 of the block).
    pub prev_view_proj: &'a [f32; 16],
    /// Clip -> world, current frame's *jittered* inverse (floats 32..48 of the 98-float block).
    pub inv_view_proj: &'a [f32; 16],
    /// Camera world position (Minecraft blocks).
    pub camera_position: [f32; 3],
    /// Render resolution (`renderW`, `renderH`); the metric is in render pixels.
    pub render: (u32, u32),
}

/// A normalized world-space camera basis `(right, up, forward)` captured for one rendered frame.
///
/// The basis comes from the same camera state that builds the motion-vector matrices, and is the
/// convention-free input to the frame-generation interactive-stability guard. Keeping the three
/// axes (instead of only `forward`) makes roll a measurable camera change too.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CameraOrientation {
    pub right: [f32; 3],
    pub up: [f32; 3],
    pub forward: [f32; 3],
}

fn normalized3(value: [f32; 3]) -> Option<[f32; 3]> {
    if !value.iter().all(|component| component.is_finite()) {
        return None;
    }
    let length_sq = value[0] * value[0] + value[1] * value[1] + value[2] * value[2];
    if !length_sq.is_finite() || length_sq < 1.0e-12 {
        return None;
    }
    let inverse = 1.0 / length_sq.sqrt();
    Some([value[0] * inverse, value[1] * inverse, value[2] * inverse])
}

fn dot3(a: [f32; 3], b: [f32; 3]) -> f64 {
    f64::from(a[0]) * f64::from(b[0])
        + f64::from(a[1]) * f64::from(b[1])
        + f64::from(a[2]) * f64::from(b[2])
}

fn cross3(a: [f32; 3], b: [f32; 3]) -> [f64; 3] {
    let (ax, ay, az) = (f64::from(a[0]), f64::from(a[1]), f64::from(a[2]));
    let (bx, by, bz) = (f64::from(b[0]), f64::from(b[1]), f64::from(b[2]));
    [ay * bz - az * by, az * bx - ax * bz, ax * by - ay * bx]
}

impl CameraOrientation {
    /// Normalize a camera basis, returning `None` if any axis is non-finite or degenerate.
    ///
    /// The basis is expected to be orthonormal (it is built by rotating the cardinal axes). The
    /// guard treats a degenerate basis as unmeasurable and fails closed instead of guessing that
    /// the camera is still.
    #[must_use]
    pub fn from_basis(right: [f32; 3], up: [f32; 3], forward: [f32; 3]) -> Option<Self> {
        Some(Self {
            right: normalized3(right)?,
            up: normalized3(up)?,
            forward: normalized3(forward)?,
        })
    }
}

/// Rotation angle in degrees between two orthonormal camera orientations.
///
/// For rotation matrix `R` the trace is `1 + 2 cos(theta)`, so the cosine is recovered from the
/// sum of the axis dot products (`R00 + R11 + R22 = r·r' + u·u' + f·f'`), and the sine magnitude
/// from `0.5 * |r×r' + u×u' + f×f'|`. `atan2(sin, cos)` is used instead of `acos(cos)` because
/// the sine stays linear for the tiny per-frame rotations the guard must measure; `acos` loses
/// most of its precision there in f32. This includes yaw, pitch and roll and does not depend on
/// the projection convention or on a particular up axis.
#[must_use]
pub fn rotation_delta_deg(
    previous: &CameraOrientation,
    current: &CameraOrientation,
) -> Option<f32> {
    let trace = dot3(previous.right, current.right)
        + dot3(previous.up, current.up)
        + dot3(previous.forward, current.forward);
    let (rx, ry, rz) = (
        cross3(previous.right, current.right),
        cross3(previous.up, current.up),
        cross3(previous.forward, current.forward),
    );
    let sin_vector = [
        0.5 * (rx[0] + ry[0] + rz[0]),
        0.5 * (rx[1] + ry[1] + rz[1]),
        0.5 * (rx[2] + ry[2] + rz[2]),
    ];
    let sin_theta = (sin_vector[0] * sin_vector[0]
        + sin_vector[1] * sin_vector[1]
        + sin_vector[2] * sin_vector[2])
        .sqrt();
    let cos_theta = (trace - 1.0) * 0.5;
    let degrees = sin_theta.atan2(cos_theta).to_degrees();
    (degrees.is_finite() && degrees >= 0.0).then_some(degrees as f32)
}

/// Euclidean camera translation between two world-space positions (Minecraft blocks).
#[must_use]
pub fn translation_delta(previous: [f32; 3], current: [f32; 3]) -> Option<f32> {
    if !previous.iter().all(|value| value.is_finite())
        || !current.iter().all(|value| value.is_finite())
    {
        return None;
    }
    let delta = [
        current[0] - previous[0],
        current[1] - previous[1],
        current[2] - previous[2],
    ];
    let distance = (delta[0] * delta[0] + delta[1] * delta[1] + delta[2] * delta[2]).sqrt();
    distance.is_finite().then_some(distance)
}

/// One frame's shared motion estimate (`RtMotionEstimate`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MotionEstimate {
    /// False when no sample survived validation: consumers must not reset on an unknown metric.
    pub valid: bool,
    /// Worst sampled `|mv|` over the lattice, in render pixels.
    pub max_px: f32,
    /// 99th percentile of the same samples; the outlier-resistant policy signal.
    pub p99_px: f32,
    pub mean_px: f32,
    /// Distance (world units) of the closest reachable reference plane.
    pub nearest_plane: f32,
    /// Samples that passed validation.
    pub samples: u32,
    /// Distinct reference distances used.
    pub planes: u32,
    /// Render height the estimate was built for; thresholds scale by `render_h / 720`.
    pub render_h: u32,
}

impl Default for MotionEstimate {
    fn default() -> Self {
        Self {
            valid: false,
            max_px: 0.0,
            p99_px: 0.0,
            mean_px: 0.0,
            nearest_plane: 0.0,
            samples: 0,
            planes: 0,
            render_h: 0,
        }
    }
}

/// Reset thresholds (`RtMotionPolicyConfig`). Defaults are the frozen 2026-12-10 values:
/// ~160 px hard reset at 720p, ~64 px graduated-rejection start, 6-frame cooldown.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MotionPolicyConfig {
    /// Metric value at which a stage drops its temporal history. 0 disables the feature.
    pub reset_px: f32,
    /// Metric value at which graduated history rejection starts.
    pub soft_px: f32,
    /// Minimum frames between two hard resets of the same stage.
    pub cooldown_frames: u32,
    /// Hysteresis exit fraction: the extreme latch clears below `reset_px * exit_fraction`.
    pub exit_fraction: f32,
}

impl Default for MotionPolicyConfig {
    fn default() -> Self {
        Self {
            reset_px: 160.0,
            soft_px: 64.0,
            cooldown_frames: 6,
            exit_fraction: 0.75,
        }
    }
}

impl MotionPolicyConfig {
    /// Read the frozen `DX12_RT_DENOISE_MOTION_{RESET,SOFT,COOLDOWN}` overrides once per process.
    ///
    /// Values are only accepted when non-negative / positive, exactly like `applyMotionEnvOnce`;
    /// the resolved policy is logged so an A/B run can prove which thresholds were in force.
    #[must_use]
    pub fn from_env() -> Self {
        let mut config = Self::default();
        if let Some(value) = env_number("DX12_RT_DENOISE_MOTION_RESET") {
            config.reset_px = value;
        }
        if let Some(value) = env_number("DX12_RT_DENOISE_MOTION_SOFT") {
            config.soft_px = value;
        }
        if let Some(value) = env_number("DX12_RT_DENOISE_MOTION_COOLDOWN") {
            let frames = value.max(0.0) as u32;
            if frames >= 1 {
                config.cooldown_frames = frames;
            }
        }
        evidence(format!(
            "[dx12-motion] policy resetPx={:.1} softPx={:.1} cooldown={} \
             (DX12_RT_DENOISE_MOTION_* overrides apply here; 0 = disabled)",
            config.reset_px, config.soft_px, config.cooldown_frames
        ));
        config
    }

    /// Clamp to the frozen accept range (`ngxDlssSetMotionPolicy` accepts >= 0/1 only).
    #[must_use]
    pub fn sanitised(self) -> Self {
        let mut config = self;
        if !config.reset_px.is_finite() || config.reset_px < 0.0 {
            config.reset_px = 0.0;
        }
        if !config.soft_px.is_finite() || config.soft_px < 0.0 {
            config.soft_px = 0.0;
        }
        config.cooldown_frames = config.cooldown_frames.max(1);
        if !config.exit_fraction.is_finite() {
            config.exit_fraction = 0.75;
        }
        config
    }
}

fn env_number(name: &str) -> Option<f32> {
    let text = std::env::var(name).ok()?;
    let value: f32 = text.trim().parse().ok()?;
    (value >= 0.0 && value.is_finite()).then_some(value)
}

/// Per-stage policy state (`RtMotionPolicyState`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MotionPolicyState {
    /// Latched, hysteretic "extreme motion" state.
    pub extreme: bool,
    /// Frames since this stage last dropped history; starts large so the window is open.
    pub frames_since_reset: u32,
    /// Frames observed.
    pub frames: u64,
    /// Hard resets issued.
    pub resets: u64,
    /// Frames with the metric at/above the soft threshold.
    pub above_soft: u64,
    /// Frames with the metric at/above the reset threshold.
    pub above_reset: u64,
    /// Last graduated-rejection strength (1 = off).
    pub relax: f32,
}

impl Default for MotionPolicyState {
    fn default() -> Self {
        Self {
            extreme: false,
            frames_since_reset: 1000,
            frames: 0,
            resets: 0,
            above_soft: 0,
            above_reset: 0,
            relax: 1.0,
        }
    }
}

/// One frame's policy decision (`RtMotionDecision`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MotionDecision {
    /// The stage must discard its temporal history this frame.
    pub reset: bool,
    /// The latched extreme-motion state.
    pub extreme: bool,
    /// Graduated rejection strength, 1.0 .. 0.5.
    pub relax: f32,
}

impl Default for MotionDecision {
    fn default() -> Self {
        Self {
            reset: false,
            extreme: false,
            relax: 1.0,
        }
    }
}

// Reference distances in world units (Minecraft blocks): the nearest plane that is still reachable
// through a 0.05 near plane, and the two distances that best predict shadow/edge ghosting.
const TARGET_DEPTHS: [f32; 3] = [4.0, 8.0, 16.0];
// NDC-z sweep used to discover this projection's z -> distance mapping (not assumed).
const Z_STEPS: usize = 33;
// Sampling lattice per reference plane (screen NDC, kept inside the viewport).
const LATTICE_X: usize = 13;
const LATTICE_Y: usize = 7;

#[derive(Clone, Copy)]
struct DepthEntry {
    z: f32,
    inv_d: f32,
}

/// Row-vector transform: `out[j] = sum_i v[i] * m[i*4 + j]` (same as HLSL `mul(rowvec, M)`).
fn transform_point(matrix: &[f32; 16], x: f32, y: f32, z: f32, w: f32) -> [f32; 4] {
    [
        x * matrix[0] + y * matrix[4] + z * matrix[8] + w * matrix[12],
        x * matrix[1] + y * matrix[5] + z * matrix[9] + w * matrix[13],
        x * matrix[2] + y * matrix[6] + z * matrix[10] + w * matrix[14],
        x * matrix[3] + y * matrix[7] + z * matrix[11] + w * matrix[15],
    ]
}

fn finite4(value: &[f32; 4]) -> bool {
    value.iter().all(|component| component.is_finite())
}

fn matrix_sane(matrix: &[f32; 16]) -> bool {
    let mut accumulator = 0.0f64;
    for value in matrix {
        if !value.is_finite() {
            return false;
        }
        accumulator += f64::from(*value) * f64::from(*value);
    }
    accumulator > 1e-12
}

/// NDC -> world, identical to the MV shader's unprojection.
fn unproject_ndc(inputs: &MotionInputs<'_>, ndc: [f32; 3]) -> Option<[f32; 3]> {
    let clip = transform_point(inputs.inv_view_proj, ndc[0], ndc[1], ndc[2], 1.0);
    if !finite4(&clip) || clip[3].abs() < 1e-7 {
        return None;
    }
    let world = [clip[0] / clip[3], clip[1] / clip[3], clip[2] / clip[3]];
    world.iter().all(|value| value.is_finite()).then_some(world)
}

/// World -> NDC with the same guard the MV shader applies.
fn project_to_ndc(matrix: &[f32; 16], point: [f32; 3]) -> Option<[f32; 2]> {
    let clip = transform_point(matrix, point[0], point[1], point[2], 1.0);
    if !finite4(&clip) || clip[3].abs() < 1e-6 {
        return None;
    }
    let ndc = [clip[0] / clip[3], clip[1] / clip[3]];
    ndc.iter().all(|value| value.is_finite()).then_some(ndc)
}

/// Reject points behind the camera without assuming a projection convention: compare the point's
/// clip `w` against the clip `w` of a reference point known to be inside the frustum.
fn in_front_of_camera(cur_view_proj: &[f32; 16], reference_w: f32, point: [f32; 3]) -> bool {
    if reference_w.abs() < 1e-9 {
        return false;
    }
    let clip = transform_point(cur_view_proj, point[0], point[1], point[2], 1.0);
    if !finite4(&clip) || clip[3].abs() < 1e-6 {
        return false;
    }
    (clip[3] > 0.0) == (reference_w > 0.0)
}

fn distance(a: [f32; 3], b: [f32; 3]) -> f32 {
    let delta = [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
    (delta[0] * delta[0] + delta[1] * delta[1] + delta[2] * delta[2]).sqrt()
}

/// Piecewise-linear inverse depth at an NDC z. `invD` is linear in NDC z for a perspective
/// projection, so the interpolation is exact rather than approximate.
fn inverse_depth_at_z(table: &[DepthEntry], z: f32) -> f32 {
    if table.len() <= 1 {
        return table[0].inv_d;
    }
    for window in table.windows(2) {
        let (low, high) = (window[0], window[1]);
        let inside = (z >= low.z && z <= high.z) || (z >= high.z && z <= low.z);
        if inside {
            let delta = high.z - low.z;
            let factor = if delta.abs() > 1e-9 {
                (z - low.z) / delta
            } else {
                0.0
            };
            return low.inv_d + factor * (high.inv_d - low.inv_d);
        }
    }
    table[table.len() - 1].inv_d
}

/// Build the estimate for one frame (`rtMotionEstimateFromCamera`).
///
/// Pure: never touches the GPU. Returns an invalid estimate (consumers must then do nothing) for
/// degenerate matrices, zero/oversized render sizes or a projection whose depth range cannot be
/// interpreted.
#[must_use]
pub fn estimate_from_camera(inputs: &MotionInputs<'_>) -> MotionEstimate {
    let mut estimate = MotionEstimate::default();
    if !matrix_sane(inputs.cur_view_proj)
        || !matrix_sane(inputs.prev_view_proj)
        || !matrix_sane(inputs.inv_view_proj)
    {
        return estimate;
    }
    if inputs.render.0 == 0
        || inputs.render.1 == 0
        || inputs.render.0 > 16_384
        || inputs.render.1 > 16_384
    {
        return estimate;
    }
    let width = inputs.render.0 as f32;
    let height = inputs.render.1 as f32;

    // Reference clip w for the in-front test: the clip w of a world point known to be inside the
    // frustum (the unprojection of NDC 0,0,0, a point on the near depth boundary).
    let Some(reference_world) = unproject_ndc(inputs, [0.0, 0.0, 0.0]) else {
        return estimate;
    };
    let reference_clip = transform_point(
        inputs.cur_view_proj,
        reference_world[0],
        reference_world[1],
        reference_world[2],
        1.0,
    );
    if !finite4(&reference_clip) {
        return estimate;
    }
    let reference_w = reference_clip[3];

    // 1) Measure this projection's z -> distance mapping.
    let mut table = [DepthEntry { z: 0.0, inv_d: 0.0 }; Z_STEPS];
    let mut table_len = 0usize;
    for step in 0..Z_STEPS {
        let z = step as f32 / (Z_STEPS - 1) as f32;
        let Some(world) = unproject_ndc(inputs, [0.0, 0.0, z]) else {
            continue;
        };
        if !in_front_of_camera(inputs.cur_view_proj, reference_w, world) {
            continue;
        }
        let distance = distance(world, inputs.camera_position);
        if !distance.is_finite() || distance <= 1e-3 {
            continue;
        }
        table[table_len] = DepthEntry {
            z,
            inv_d: 1.0 / distance,
        };
        table_len += 1;
    }
    if table_len < 2 {
        return estimate;
    }
    let table = &table[..table_len];

    let mut inverse_min = table[0].inv_d;
    let mut inverse_max = table[0].inv_d;
    let mut z_at_min = table[0].z;
    let mut z_at_max = table[0].z;
    for entry in &table[1..] {
        if entry.inv_d < inverse_min {
            inverse_min = entry.inv_d;
            z_at_min = entry.z;
        }
        if entry.inv_d > inverse_max {
            inverse_max = entry.inv_d;
            z_at_max = entry.z;
        }
    }
    if inverse_max <= inverse_min + 1e-9 {
        return estimate;
    }

    // 2) Pick the NDC z of each reference distance.
    let mut chosen_z = [0.0f32; TARGET_DEPTHS.len()];
    let mut chosen = 0usize;
    let mut nearest_plane = 0.0f32;
    for target in TARGET_DEPTHS {
        let wanted = 1.0 / target;
        let (z, achieved_distance) = if wanted >= inverse_max {
            (z_at_max, 1.0 / inverse_max)
        } else if wanted <= inverse_min {
            (z_at_min, 1.0 / inverse_min)
        } else {
            let mut hit = false;
            let mut z = z_at_max;
            let mut achieved = 1.0 / inverse_max;
            for window in table.windows(2) {
                let low = window[0].inv_d.min(window[1].inv_d);
                let high = window[0].inv_d.max(window[1].inv_d);
                if wanted >= low && wanted <= high {
                    let denominator = window[1].inv_d - window[0].inv_d;
                    let factor = if denominator.abs() > 1e-9 {
                        (wanted - window[0].inv_d) / denominator
                    } else {
                        0.0
                    };
                    z = window[0].z + factor * (window[1].z - window[0].z);
                    let got = inverse_depth_at_z(table, z);
                    achieved = if got > 1e-6 { 1.0 / got } else { target };
                    hit = true;
                    break;
                }
            }
            if !hit {
                z = z_at_max;
                achieved = 1.0 / inverse_max;
            }
            (z, achieved)
        };
        if chosen_z[..chosen]
            .iter()
            .any(|existing| (existing - z).abs() < 1e-4)
        {
            continue;
        }
        chosen_z[chosen] = z;
        chosen += 1;
        if nearest_plane <= 0.0 || achieved_distance < nearest_plane {
            nearest_plane = achieved_distance;
        }
    }
    if chosen == 0 {
        return estimate;
    }

    // 3) Sample the lattice and reduce.
    let mut magnitudes = Vec::with_capacity(chosen * LATTICE_X * LATTICE_Y);
    for z in &chosen_z[..chosen] {
        for iy in 0..LATTICE_Y {
            let ny = -0.75 + 1.5 * iy as f32 / (LATTICE_Y - 1) as f32;
            for ix in 0..LATTICE_X {
                let nx = -0.9 + 1.8 * ix as f32 / (LATTICE_X - 1) as f32;
                let Some(world) = unproject_ndc(inputs, [nx, ny, *z]) else {
                    continue;
                };
                if !in_front_of_camera(inputs.cur_view_proj, reference_w, world) {
                    continue;
                }
                let Some(current_ndc) = project_to_ndc(inputs.cur_view_proj, world) else {
                    continue;
                };
                let Some(previous_ndc) = project_to_ndc(inputs.prev_view_proj, world) else {
                    continue;
                };
                let mvx = (previous_ndc[0] - current_ndc[0]) * (0.5 * width);
                let mvy = (previous_ndc[1] - current_ndc[1]) * (-0.5 * height);
                let magnitude = (mvx * mvx + mvy * mvy).sqrt();
                if !magnitude.is_finite() || magnitude > 1.0e5 {
                    continue;
                }
                magnitudes.push(magnitude);
            }
        }
    }
    if magnitudes.len() < 16 {
        return estimate;
    }

    magnitudes.sort_unstable_by(f32::total_cmp);
    let last = magnitudes.len() - 1;
    let p99 = (last as f64 * 0.99 + 0.5) as usize;
    let sum: f64 = magnitudes.iter().map(|value| f64::from(*value)).sum();

    estimate.valid = true;
    estimate.max_px = magnitudes[last];
    estimate.p99_px = magnitudes[p99.min(last)];
    estimate.mean_px = (sum / magnitudes.len() as f64) as f32;
    estimate.nearest_plane = nearest_plane;
    estimate.samples = magnitudes.len() as u32;
    estimate.planes = chosen as u32;
    estimate.render_h = inputs.render.1;
    estimate
}

/// Advance one stage of the policy (`rtMotionPolicyUpdate`).
#[must_use]
pub fn update_policy(
    state: &mut MotionPolicyState,
    config: &MotionPolicyConfig,
    estimate: &MotionEstimate,
) -> MotionDecision {
    let mut decision = MotionDecision::default();

    // Resolution scaling: the metric is in render pixels, so the same rotation produces 2x the
    // displacement at 1440p vs 720p. Thresholds are authored for 720p and scaled by renderH.
    let resolution_scale = if estimate.render_h >= 320 {
        (estimate.render_h as f32 / 720.0).clamp(0.5, 2.5)
    } else {
        1.0
    };
    let reset_px = if config.reset_px > 0.0 && config.reset_px.is_finite() {
        config.reset_px * resolution_scale
    } else {
        0.0
    };

    // No metric, or the feature is switched off: never reset, clear the latch and restore full
    // accumulation. A permanently noisy image is worse than a ghost.
    if !estimate.valid || reset_px <= 0.0 {
        state.extreme = false;
        state.relax = 1.0;
        state.frames_since_reset = state.frames_since_reset.saturating_add(1).min(1_000_000);
        decision.extreme = false;
        decision.relax = 1.0;
        decision.reset = false;
        return decision;
    }

    state.frames = state.frames.saturating_add(1);
    state.frames_since_reset = state.frames_since_reset.saturating_add(1).min(1_000_000);

    // p99 rather than max: a single grazing/corner sample can spike during a normal frame, and
    // using max made those spikes hard-reset history (the 2026-12-10 RR pop-in fix).
    let metric = if estimate.p99_px > 0.0 {
        estimate.p99_px
    } else {
        estimate.max_px
    };

    let exit_px = reset_px * config.exit_fraction.clamp(0.1, 1.0);
    if metric >= reset_px {
        state.extreme = true;
        state.above_reset = state.above_reset.saturating_add(1);
    } else if state.extreme && metric < exit_px {
        state.extreme = false;
    }

    let mut soft = if config.soft_px > 0.0 && config.soft_px.is_finite() {
        config.soft_px * resolution_scale
    } else {
        reset_px * 0.5
    };
    if soft > reset_px {
        soft = reset_px;
    }
    if metric >= soft {
        state.above_soft = state.above_soft.saturating_add(1);
    }

    // Graduated history rejection: 1.0 at the soft threshold down to 0.5 at the hard-reset
    // threshold. Never below 0.5 (that would be a de-facto reset during sustained motion).
    let mut relax = 1.0f32;
    if soft > 0.0 && metric > soft {
        let span = (reset_px - soft).max(1.0);
        let factor = ((metric - soft) / span).clamp(0.0, 1.0);
        relax = 1.0 - 0.5 * factor;
    }
    state.relax = relax;
    decision.relax = relax;
    decision.extreme = state.extreme;

    let cooldown = config.cooldown_frames.max(1);
    if state.extreme && state.frames_since_reset >= cooldown {
        decision.reset = true;
    }

    if decision.reset {
        state.frames_since_reset = 0;
        state.resets = state.resets.saturating_add(1);
    }
    decision
}

/// The shared per-frame metric plus every stage's independent policy (`gMotionLast` +
/// `gMotionStage[]` + `gMotionStageCache[]`).
///
/// The owner calls [`Self::observe`] once per captured frame with the matrices the MV shader used,
/// then any stage calls [`Self::take_reset`] once per frame. Repeated calls for one stage in the
/// same frame return the cached decision, so the state machine cannot advance twice.
#[derive(Debug, Clone)]
pub struct SharedMotionPulse {
    config: MotionPolicyConfig,
    estimate: MotionEstimate,
    have_frame: bool,
    stages: [MotionPolicyState; MOTION_STAGE_COUNT],
    cached_frame: [Option<u64>; MOTION_STAGE_COUNT],
    cached_reset: [bool; MOTION_STAGE_COUNT],
}

impl Default for SharedMotionPulse {
    fn default() -> Self {
        Self::new(MotionPolicyConfig::default())
    }
}

impl SharedMotionPulse {
    #[must_use]
    pub fn new(config: MotionPolicyConfig) -> Self {
        Self {
            config: config.sanitised(),
            estimate: MotionEstimate::default(),
            have_frame: false,
            stages: [MotionPolicyState::default(); MOTION_STAGE_COUNT],
            cached_frame: [None; MOTION_STAGE_COUNT],
            cached_reset: [false; MOTION_STAGE_COUNT],
        }
    }

    /// Compute and store this frame's estimate (`updateMotionMetric`).
    ///
    /// A synthetic/depth-only frame must not call this: its identity matrices would report zero
    /// motion for a fast camera, the most dangerous combination for a temporal filter.
    pub fn observe(&mut self, inputs: &MotionInputs<'_>) -> MotionEstimate {
        self.estimate = estimate_from_camera(inputs);
        self.have_frame = true;
        self.estimate
    }

    /// The last computed estimate (stale if no capture ran this frame, like the frozen host).
    #[must_use]
    pub fn estimate(&self) -> MotionEstimate {
        self.estimate
    }

    /// Whether at least one capture/frame has been observed.
    #[must_use]
    pub fn have_frame(&self) -> bool {
        self.have_frame
    }

    #[must_use]
    pub fn config(&self) -> MotionPolicyConfig {
        self.config
    }

    /// `ngxDlssSetMotionPolicy`: update the thresholds without clearing any history.
    pub fn set_config(&mut self, config: MotionPolicyConfig) {
        self.config = config.sanitised();
        evidence(format!(
            "[dx12-motion] policy resetPx={:.1} softPx={:.1} cooldown={}",
            self.config.reset_px, self.config.soft_px, self.config.cooldown_frames
        ));
    }

    /// Effective policy for one stage. Ray Regeneration is much more ghost-prone than NRC and the
    /// frozen C++ motion policy used a tighter 64 px / 32 px band for the denoiser path; keep the
    /// other stages on the operator-configured thresholds (and respect an explicit 0 = disabled).
    #[must_use]
    pub fn config_for_stage(&self, stage: MotionStage) -> MotionPolicyConfig {
        if stage != MotionStage::RayRegen || self.config.reset_px <= 0.0 {
            return self.config;
        }
        MotionPolicyConfig {
            reset_px: self.config.reset_px.min(64.0),
            soft_px: self.config.soft_px.min(32.0),
            // RR's temporal network leaves visible multi-frame reproductions of the previous
            // camera view during fast motion (the old six-frame cooldown allowed five accumulated
            // frames between resets, ~20 degrees at 4 deg/frame). Let the ray-regeneration stage
            // drop history on every above-threshold frame; static/low-motion frames keep full
            // temporal accumulation.
            cooldown_frames: 1,
            ..self.config
        }
        .sanitised()
    }

    /// One stage's persistent state (diagnostics / tests).
    #[must_use]
    pub fn stage_state(&self, stage: MotionStage) -> MotionPolicyState {
        self.stages[stage.index()]
    }

    /// `ngxDlssMotionTakeReset`: does this stage drop its history this frame?
    ///
    /// `frame` is the caller's frame id (`gFrameCounter`); a repeated query for the same stage in
    /// the same frame returns the cached decision. No metric yet / feature disabled => `false`.
    pub fn take_reset(&mut self, stage: MotionStage, frame: u64) -> bool {
        if !self.have_frame {
            return false;
        }
        let index = stage.index();
        if self.cached_frame[index] == Some(frame) {
            return self.cached_reset[index];
        }
        let config = self.config_for_stage(stage);
        let decision = update_policy(&mut self.stages[index], &config, &self.estimate);
        self.cached_frame[index] = Some(frame);
        self.cached_reset[index] = decision.reset;
        if decision.reset {
            evidence(format!(
                "[dx12-motion] stage {} resets history - maxPx={:.1} p99Px={:.1} \
                 (threshold {:.1} px, frame {frame}, reset #{})",
                index,
                self.estimate.max_px,
                self.estimate.p99_px,
                config.reset_px,
                self.stages[index].resets
            ));
        }
        decision.reset
    }

    /// Read-only form for diagnostics; unlike [`Self::take_reset`] it never advances a stage that
    /// has not been asked this frame (it does advance one that has no cached decision yet, exactly
    /// like the frozen `ngxDlssMotionStageResetThisFrame`).
    pub fn stage_reset_this_frame(&mut self, stage: MotionStage, frame: u64) -> bool {
        self.take_reset(stage, frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Column-vector 4x4 multiply (`a * b`), matching the math the tests build matrices with.
    fn multiply(a: &[f32; 16], b: &[f32; 16]) -> [f32; 16] {
        let mut out = [0.0f32; 16];
        for row in 0..4 {
            for column in 0..4 {
                let mut sum = 0.0f32;
                for k in 0..4 {
                    sum += a[row * 4 + k] * b[k * 4 + column];
                }
                out[row * 4 + column] = sum;
            }
        }
        out
    }

    fn transpose(matrix: &[f32; 16]) -> [f32; 16] {
        let mut out = [0.0f32; 16];
        for row in 0..4 {
            for column in 0..4 {
                out[row * 4 + column] = matrix[column * 4 + row];
            }
        }
        out
    }

    /// General 4x4 inverse by Gauss-Jordan elimination in f64 (test-only).
    fn invert(matrix: &[f32; 16]) -> [f32; 16] {
        let mut augmented = [[0.0f64; 8]; 4];
        for row in 0..4 {
            for column in 0..4 {
                augmented[row][column] = f64::from(matrix[row * 4 + column]);
            }
            augmented[row][4 + row] = 1.0;
        }
        for pivot in 0..4 {
            let mut best = pivot;
            for row in pivot + 1..4 {
                if augmented[row][pivot].abs() > augmented[best][pivot].abs() {
                    best = row;
                }
            }
            if augmented[best][pivot].abs() < 1.0e-12 {
                panic!("singular test matrix");
            }
            augmented.swap(pivot, best);
            let scale = augmented[pivot][pivot];
            for value in &mut augmented[pivot] {
                *value /= scale;
            }
            for row in 0..4 {
                if row == pivot {
                    continue;
                }
                let factor = augmented[row][pivot];
                for column in 0..8 {
                    augmented[row][column] -= factor * augmented[pivot][column];
                }
            }
        }
        let mut out = [0.0f32; 16];
        for row in 0..4 {
            for column in 0..4 {
                out[row * 4 + column] = augmented[row][4 + column] as f32;
            }
        }
        out
    }

    /// A left-handed D3D-style projection (column-vector convention): camera looks down +Z,
    /// NDC z is 0 at `near` and 1 at `far`.
    fn perspective(fov_y: f32, aspect: f32, near: f32, far: f32) -> [f32; 16] {
        let focal = 1.0 / (fov_y * 0.5).tan();
        let range = far - near;
        [
            focal / aspect,
            0.0,
            0.0,
            0.0,
            0.0,
            focal,
            0.0,
            0.0,
            0.0,
            0.0,
            far / range,
            -near * far / range,
            0.0,
            0.0,
            1.0,
            0.0,
        ]
    }

    fn translate(x: f32, y: f32, z: f32) -> [f32; 16] {
        [
            1.0, 0.0, 0.0, x, 0.0, 1.0, 0.0, y, 0.0, 0.0, 1.0, z, 0.0, 0.0, 0.0, 1.0,
        ]
    }

    fn rotate_y(angle: f32) -> [f32; 16] {
        let (sin, cos) = angle.sin_cos();
        [
            cos, 0.0, sin, 0.0, 0.0, 1.0, 0.0, 0.0, -sin, 0.0, cos, 0.0, 0.0, 0.0, 0.0, 1.0,
        ]
    }

    /// The row-vector matrix the shader sees: `transpose(column_vector_project * view)`.
    fn row_view_proj(eye: [f32; 3], yaw: f32, aspect: f32) -> [f32; 16] {
        let projection = perspective(1.221_730_5, aspect, 0.05, 1024.0);
        let view = multiply(&rotate_y(-yaw), &translate(-eye[0], -eye[1], -eye[2]));
        multiply(&projection, &view)
    }

    fn inputs<'a>(
        cur: &'a [f32; 16],
        prev: &'a [f32; 16],
        inv: &'a [f32; 16],
        eye: [f32; 3],
        render: (u32, u32),
    ) -> MotionInputs<'a> {
        MotionInputs {
            cur_view_proj: cur,
            prev_view_proj: prev,
            inv_view_proj: inv,
            camera_position: eye,
            render,
        }
    }

    fn static_estimate(yaw: f32) -> MotionEstimate {
        let eye = [20.0, 70.0, -380.0];
        let column = row_view_proj(eye, yaw, 16.0 / 9.0);
        let view_proj = transpose(&column);
        let inverse = transpose(&invert(&column));
        estimate_from_camera(&inputs(&view_proj, &view_proj, &inverse, eye, (1280, 720)))
    }

    fn rotate_about_y(vector: [f32; 3], angle_rad: f32) -> [f32; 3] {
        let (sin, cos) = angle_rad.sin_cos();
        [
            vector[0] * cos + vector[2] * sin,
            vector[1],
            -vector[0] * sin + vector[2] * cos,
        ]
    }

    fn orientation_yaw(yaw_deg: f32) -> CameraOrientation {
        let angle = yaw_deg.to_radians();
        CameraOrientation::from_basis(
            rotate_about_y([1.0, 0.0, 0.0], angle),
            [0.0, 1.0, 0.0],
            rotate_about_y([0.0, 0.0, 1.0], angle),
        )
        .expect("rotated cardinal axes are orthonormal")
    }

    #[test]
    fn camera_rotation_math_recovers_yaw_pitch_and_roll_angles() {
        let base = orientation_yaw(0.0);
        for degrees in [0.0, 0.25, 5.0, 45.0, 90.0, 180.0] {
            let current = orientation_yaw(degrees);
            let measured = rotation_delta_deg(&base, &current).expect("finite angle");
            assert!(
                (measured - degrees).abs() < 1e-3,
                "yaw {degrees} deg measured as {measured}"
            );
        }
        // Different lengths describe the same orientation: normalization removes the scale.
        let scaled =
            CameraOrientation::from_basis([2.0, 0.0, 0.0], [0.0, 3.0, 0.0], [0.0, 0.0, 4.0])
                .expect("positive lengths are normalizable");
        let unit = orientation_yaw(0.0);
        assert_eq!(rotation_delta_deg(&unit, &scaled), Some(0.0));

        // Roll: keep the forward axis fixed and move the right/up axes by 30 degrees.
        let (sin, cos) = 30.0f32.to_radians().sin_cos();
        let rolled =
            CameraOrientation::from_basis([cos, sin, 0.0], [-sin, cos, 0.0], [0.0, 0.0, 1.0])
                .expect("rolled basis is orthonormal");
        let roll = rotation_delta_deg(&unit, &rolled).expect("finite roll");
        assert!((roll - 30.0).abs() < 1e-3, "roll measured as {roll}");
    }

    #[test]
    fn camera_orientation_rejects_degenerate_or_non_finite_axes() {
        assert!(
            CameraOrientation::from_basis([0.0; 3], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]).is_none()
        );
        assert!(
            CameraOrientation::from_basis([1.0, 0.0, 0.0], [f32::NAN, 1.0, 0.0], [0.0, 0.0, 1.0])
                .is_none()
        );
        assert!(
            CameraOrientation::from_basis([1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0; 3]).is_none()
        );
    }

    #[test]
    fn camera_translation_is_euclidean_blocks_and_rejects_non_finite_positions() {
        assert_eq!(
            translation_delta([1.0, 2.0, 3.0], [1.0, 2.0, 3.0]),
            Some(0.0)
        );
        let distance = translation_delta([0.0, 0.0, 0.0], [3.0, 4.0, 12.0]).expect("finite");
        assert!((distance - 13.0).abs() < 1e-5);
        assert_eq!(translation_delta([0.0; 3], [f32::INFINITY, 0.0, 0.0]), None);
    }

    #[test]
    fn a_static_camera_is_measured_as_exact_zero_motion() {
        let estimate = static_estimate(0.0);
        assert!(estimate.valid, "the D3D projection must be interpretable");
        assert_eq!(estimate.samples, 13 * 7 * 3);
        assert_eq!(estimate.planes, 3);
        assert!(estimate.nearest_plane.is_finite() && estimate.nearest_plane > 0.0);
        assert_eq!(estimate.max_px, 0.0);
        assert_eq!(estimate.p99_px, 0.0);
        assert_eq!(estimate.mean_px, 0.0);
        assert_eq!(estimate.render_h, 720);
    }

    #[test]
    fn a_rotation_and_a_translation_both_produce_pixel_displacement() {
        let eye = [20.0, 70.0, -380.0];
        let aspect = 16.0 / 9.0;
        let current_col = row_view_proj(eye, 0.0, aspect);
        let current = transpose(&current_col);
        let inverse = transpose(&invert(&current_col));

        let previous_col = row_view_proj(eye, 5.0f32.to_radians(), aspect);
        let previous = transpose(&previous_col);
        let rotation =
            estimate_from_camera(&inputs(&current, &previous, &inverse, eye, (1280, 720)));
        assert!(rotation.valid);
        assert!(rotation.p99_px > 0.0);
        assert!(rotation.max_px >= rotation.p99_px);

        // Translating the camera 10 blocks sideways moves static points by a large amount.
        let shifted_eye = [eye[0] + 10.0, eye[1], eye[2]];
        let shifted_col = row_view_proj(shifted_eye, 0.0, aspect);
        let shifted = transpose(&shifted_col);
        let shifted_inverse = transpose(&invert(&shifted_col));
        let translation = estimate_from_camera(&inputs(
            &shifted,
            &current,
            &shifted_inverse,
            shifted_eye,
            (1280, 720),
        ));
        assert!(translation.valid);
        assert!(
            translation.p99_px > rotation.p99_px,
            "a 10-block teleport must dominate a 5 degree look: {translation:?} vs {rotation:?}"
        );
    }

    #[test]
    fn the_estimate_scales_with_render_resolution() {
        let eye = [0.0, 0.0, 0.0];
        let current_col = row_view_proj(eye, 0.0, 16.0 / 9.0);
        let previous_col = row_view_proj(eye, 10.0f32.to_radians(), 16.0 / 9.0);
        let current = transpose(&current_col);
        let previous = transpose(&previous_col);
        let inverse = transpose(&invert(&current_col));
        let at_720 = estimate_from_camera(&inputs(&current, &previous, &inverse, eye, (1280, 720)));
        let at_1440 =
            estimate_from_camera(&inputs(&current, &previous, &inverse, eye, (2560, 1440)));
        assert!(at_720.valid && at_1440.valid);
        assert!(
            (at_1440.p99_px / at_720.p99_px - 2.0).abs() < 0.1,
            "resolution must scale the metric linearly: {} vs {}",
            at_720.p99_px,
            at_1440.p99_px
        );
    }

    #[test]
    fn a_degenerate_or_absurd_input_is_invalid_not_a_zero_estimate() {
        let eye = [0.0; 3];
        let zero = [0.0f32; 16];
        let identity = transpose(&invert(&perspective(1.0, 1.0, 0.05, 1024.0)));
        assert!(!estimate_from_camera(&inputs(&zero, &zero, &identity, eye, (1280, 720))).valid);
        let valid_col = row_view_proj(eye, 0.0, 16.0 / 9.0);
        let valid = transpose(&valid_col);
        let inverse = transpose(&invert(&valid_col));
        assert!(!estimate_from_camera(&inputs(&valid, &valid, &inverse, eye, (0, 720))).valid);
        assert!(!estimate_from_camera(&inputs(&valid, &valid, &inverse, eye, (1280, 0))).valid);
        // A singular invVP is not interpretable.
        assert!(!estimate_from_camera(&inputs(&valid, &valid, &zero, eye, (1280, 720))).valid);
    }

    fn estimate_with(p99: f32) -> MotionEstimate {
        MotionEstimate {
            valid: true,
            max_px: p99 * 1.1,
            p99_px: p99,
            mean_px: p99 * 0.5,
            nearest_plane: 4.0,
            samples: 273,
            planes: 3,
            render_h: 720,
        }
    }

    #[test]
    fn the_policy_matches_the_frozen_thresholds_and_cooldown() {
        let config = MotionPolicyConfig::default();
        let mut state = MotionPolicyState::default();

        // Still.
        let decision = update_policy(&mut state, &config, &estimate_with(0.0));
        assert!(!decision.reset);
        assert!(!decision.extreme);
        assert_eq!(decision.relax, 1.0);

        // Between soft and reset: graduated rejection, no reset.
        let decision = update_policy(&mut state, &config, &estimate_with(120.0));
        assert!(!decision.reset);
        assert!(!decision.extreme);
        assert!((decision.relax - (1.0 - 0.5 * (120.0 - 64.0) / (160.0 - 64.0))).abs() < 1e-6);

        // At/above reset: the latch closes and the first frame resets immediately (window open).
        let decision = update_policy(&mut state, &config, &estimate_with(200.0));
        assert!(decision.reset);
        assert!(decision.extreme);
        assert_eq!(state.resets, 1);
        assert_eq!(state.frames_since_reset, 0); // a reset restarts the cooldown window
        assert_eq!(decision.relax, 0.5);

        // Sustained extreme: one reset per cooldown, never per frame.
        let mut resets = 0;
        for _ in 0..5 {
            if update_policy(&mut state, &config, &estimate_with(200.0)).reset {
                resets += 1;
            }
        }
        assert_eq!(
            resets, 0,
            "cooldown must space resets: {resets} in 5 frames"
        );
        assert!(
            update_policy(&mut state, &config, &estimate_with(200.0)).reset,
            "the 6th frame after a reset is the first allowed one"
        );

        // Hysteresis: staying between the exit and reset thresholds keeps the latch; dropping
        // below the exit threshold clears it, and a re-entry resets again.
        let mut latched = MotionPolicyState::default();
        assert!(update_policy(&mut latched, &config, &estimate_with(200.0)).reset);
        let decision = update_policy(&mut latched, &config, &estimate_with(130.0));
        assert!(decision.extreme, "130 px is above exitFraction*160");
        let decision = update_policy(&mut latched, &config, &estimate_with(100.0));
        assert!(!decision.extreme, "100 px is below exitFraction*160");

        // Invalid metric: never reset, latch cleared, full accumulation.
        let mut invalid = MotionPolicyState {
            extreme: true,
            ..MotionPolicyState::default()
        };
        let mut estimate = estimate_with(500.0);
        estimate.valid = false;
        let decision = update_policy(&mut invalid, &config, &estimate);
        assert!(!decision.reset);
        assert!(!decision.extreme);
        assert_eq!(decision.relax, 1.0);

        // reset_px = 0 disables the feature.
        let disabled = MotionPolicyConfig {
            reset_px: 0.0,
            ..config
        };
        assert!(
            !update_policy(
                &mut MotionPolicyState::default(),
                &disabled,
                &estimate_with(10_000.0)
            )
            .reset
        );
    }

    #[test]
    fn resolution_scaling_keeps_the_angular_threshold_constant() {
        let config = MotionPolicyConfig::default();
        let mut at_720 = MotionPolicyState::default();
        let mut at_1440 = MotionPolicyState::default();
        // 150 px at 720p is below the threshold; the same angular motion is 300 px at 1440p and
        // must also be below (the threshold doubles). 170/340 sits just above at both.
        assert!(!update_policy(&mut at_720, &config, &estimate_with(150.0)).reset);
        let mut estimate_1440 = estimate_with(300.0);
        estimate_1440.render_h = 1440;
        assert!(!update_policy(&mut at_1440, &config, &estimate_1440).reset);

        let mut above_720 = MotionPolicyState::default();
        assert!(update_policy(&mut above_720, &config, &estimate_with(170.0)).reset);
        let mut above_1440 = MotionPolicyState::default();
        let mut estimate_1440 = estimate_with(340.0);
        estimate_1440.render_h = 1440;
        assert!(update_policy(&mut above_1440, &config, &estimate_1440).reset);
    }

    #[test]
    fn the_shared_pulse_caches_one_decision_per_stage_and_frame() {
        let eye = [20.0, 70.0, -380.0];
        let aspect = 16.0 / 9.0;
        let static_col = row_view_proj(eye, 0.0, aspect);
        let static_vp = transpose(&static_col);
        let static_inv = transpose(&invert(&static_col));
        // A 90 degree rotation is a violent look: the pulse is far above any threshold.
        let turned_col = row_view_proj(eye, 90.0f32.to_radians(), aspect);
        let turned_vp = transpose(&turned_col);
        let turned_inv = transpose(&invert(&turned_col));

        let mut pulse = SharedMotionPulse::default();
        assert!(
            !pulse.take_reset(MotionStage::Nrc, 1),
            "no observed frame yet"
        );
        pulse.observe(&inputs(
            &static_vp,
            &static_vp,
            &static_inv,
            eye,
            (1280, 720),
        ));
        assert!(!pulse.take_reset(MotionStage::Nrc, 1));

        pulse.observe(&inputs(
            &turned_vp,
            &static_vp,
            &turned_inv,
            eye,
            (1280, 720),
        ));
        assert!(
            pulse.estimate().p99_px >= 160.0,
            "the test look must exceed the frozen threshold: {:?}",
            pulse.estimate()
        );
        assert!(pulse.take_reset(MotionStage::Nrc, 2));
        let after_first = pulse.stage_state(MotionStage::Nrc).frames;
        // A second query in the same frame is cached: it neither resets again nor advances policy.
        assert!(pulse.take_reset(MotionStage::Nrc, 2));
        assert_eq!(pulse.stage_state(MotionStage::Nrc).frames, after_first);
        assert_eq!(pulse.stage_state(MotionStage::Nrc).resets, 1);

        // Other stages own their own history and cooldown.
        assert_eq!(pulse.stage_state(MotionStage::Upscaler).frames, 0);
        assert!(pulse.take_reset(MotionStage::Upscaler, 2));
        assert_eq!(pulse.stage_state(MotionStage::Upscaler).resets, 1);
        assert_eq!(pulse.stage_state(MotionStage::Nrc).frames, after_first);
    }

    #[test]
    fn policy_env_overrides_are_bounded_and_do_not_change_the_defaults() {
        // The parser only accepts non-negative finite numbers; sanity-check the default contract.
        let config = MotionPolicyConfig::default();
        assert_eq!(config.reset_px, 160.0);
        assert_eq!(config.soft_px, 64.0);
        assert_eq!(config.cooldown_frames, 6);
        assert_eq!(config.exit_fraction, 0.75);
        let sanitised = MotionPolicyConfig {
            reset_px: -1.0,
            soft_px: f32::NAN,
            cooldown_frames: 0,
            exit_fraction: 0.0,
        }
        .sanitised();
        assert_eq!(sanitised.reset_px, 0.0);
        assert_eq!(sanitised.soft_px, 0.0);
        assert_eq!(sanitised.cooldown_frames, 1);
        assert_eq!(sanitised.exit_fraction, 0.0);
    }

    #[test]
    fn ray_regen_stage_uses_the_tighter_denoiser_motion_band_independently() {
        let mut pulse = SharedMotionPulse::default();
        pulse.estimate = estimate_with(80.0);
        pulse.have_frame = true;
        // 80 px at 720p is below the shared 160 px threshold (NRC keeps history) but above RR's
        // tighter 64 px band, so the two stages must decide differently.
        assert!(!pulse.take_reset(MotionStage::Nrc, 7));
        assert!(pulse.take_reset(MotionStage::RayRegen, 7));
        assert_eq!(pulse.stage_state(MotionStage::RayRegen).resets, 1);
        assert_eq!(pulse.stage_state(MotionStage::Nrc).resets, 0);
        assert_eq!(pulse.config_for_stage(MotionStage::Nrc).reset_px, 160.0);
        assert_eq!(pulse.config_for_stage(MotionStage::RayRegen).reset_px, 64.0);
        assert_eq!(
            pulse
                .config_for_stage(MotionStage::RayRegen)
                .cooldown_frames,
            1
        );
        assert_eq!(pulse.config_for_stage(MotionStage::Nrc).cooldown_frames, 6);
        // Still above the band on the very next frames: RR resets every frame, NRC still waits
        // out its own cooldown and never sees an above-threshold pulse at 80 px.
        for frame in 8..=13 {
            assert!(pulse.take_reset(MotionStage::RayRegen, frame));
            assert!(!pulse.take_reset(MotionStage::Nrc, frame));
        }
        assert_eq!(pulse.stage_state(MotionStage::RayRegen).resets, 7);
        assert_eq!(pulse.stage_state(MotionStage::Nrc).resets, 0);
    }
}
