//! W4.6 glass: world-space GLASS triangles collected by the scene decoder + the CPU coverage
//! raster behind `dx12RtGlassMask` (`dx12_rt_scene.cpp:1118-1146`, `:3679-3771`).
//!
//! The transport is the oracle's: 9 floats per triangle (three world-space vertices), trivial
//! clip only (no near/far clipping), **no depth test**, and a column-vector `viewProj`
//! (`clip = M * v`). Coverage counts distinct pixels once (the union of every triangle). Returns
//! `0` when no glass is collected and `-1` for a bad input (`width/height <= 0`, no matrix, a
//! non-finite matrix).
//!
//! Collection: the oracle classifies translucent triangles as glass through the block-material
//! grid (`rtxCollectGlassTriangles`). That grid (`dx12RtSectionMaterials` / `dx12RtxMaterialsSet`)
//! is still an ABI stub in the Rust port, so the decoder collects a section's **layer-2
//! translucent** triangles only when the collector is explicitly enabled
//! ([`GlassSet::set_collect_translucent`]) — a diagnostic opt-in, not a guess. With material data
//! the same [`GlassSet::replace_section`] entry point takes the classified triangles, so the raster
//! and export do not change when W4.10 wires the material tables.

use std::collections::HashMap;

/// GLASS triangles keyed by the section node (`SectionPos.asLong`).
#[derive(Debug, Default)]
pub struct GlassSet {
    sections: HashMap<i64, Vec<f32>>,
    collect_translucent: bool,
}

impl GlassSet {
    /// An empty set.
    pub fn new() -> Self {
        Self::default()
    }

    /// Enable the material-grid-less diagnostic path: layer-2 triangles are collected as glass.
    pub fn set_collect_translucent(&mut self, enabled: bool) {
        self.collect_translucent = enabled;
    }

    /// Whether the diagnostic translucent-as-glass collection is enabled.
    pub const fn collects_translucent(&self) -> bool {
        self.collect_translucent
    }

    /// Replace one section's triangles (9 floats each). Empty input removes the section.
    pub fn replace_section(&mut self, node: i64, triangles: &[f32]) {
        if triangles.is_empty() {
            self.sections.remove(&node);
        } else {
            self.sections
                .insert(node, triangles[..triangles.len() / 9 * 9].to_vec());
        }
    }

    /// Drop one section.
    pub fn remove_section(&mut self, node: i64) -> bool {
        self.sections.remove(&node).is_some()
    }

    /// Clear every collected triangle (scene reset).
    pub fn clear(&mut self) {
        self.sections.clear();
    }

    /// Total triangles.
    pub fn triangle_count(&self) -> usize {
        self.sections
            .values()
            .map(|triangles| triangles.len() / 9)
            .sum()
    }

    /// Sections with at least one triangle.
    pub fn section_count(&self) -> usize {
        self.sections
            .values()
            .filter(|triangles| !triangles.is_empty())
            .count()
    }

    /// The collected float stream (diagnostic).
    pub fn triangles(&self) -> impl Iterator<Item = &[f32]> {
        self.sections.values().map(Vec::as_slice)
    }

    /// Rasterize the union coverage. `-1` for bad input, `0` with no triangles.
    ///
    /// The math is the oracle's raster verbatim: project each vertex with the column-vector
    /// `viewProj`, skip a vertex behind/on the near plane (`w <= 1e-5`), bounding-box the triangle,
    /// and count pixel centres inside (barycentric, area form). No depth buffer is consulted.
    pub fn rasterize(&self, view_proj: &[f32; 16], width: i32, height: i32) -> i32 {
        if width <= 0 || height <= 0 || !view_proj.iter().all(|value| value.is_finite()) {
            return -1;
        }
        let triangles = self.triangle_count();
        if triangles == 0 {
            return 0;
        }
        let width_u = width as usize;
        let height_u = height as usize;
        let mut mask = vec![0u8; width_u * height_u];
        let project = |x: f32, y: f32, z: f32| -> Option<(f32, f32)> {
            let cx = view_proj[0] * x + view_proj[1] * y + view_proj[2] * z + view_proj[3];
            let cy = view_proj[4] * x + view_proj[5] * y + view_proj[6] * z + view_proj[7];
            let cw = view_proj[12] * x + view_proj[13] * y + view_proj[14] * z + view_proj[15];
            if cw <= 1e-5 || !cw.is_finite() {
                return None;
            }
            Some((
                (cx / cw * 0.5 + 0.5) * width as f32,
                (0.5 - cy / cw * 0.5) * height as f32,
            ))
        };
        let mut covered = 0;
        for stream in self.sections.values() {
            for triangle in stream.chunks_exact(9) {
                let Some((x0, y0)) = project(triangle[0], triangle[1], triangle[2]) else {
                    continue;
                };
                let Some((x1, y1)) = project(triangle[3], triangle[4], triangle[5]) else {
                    continue;
                };
                let Some((x2, y2)) = project(triangle[6], triangle[7], triangle[8]) else {
                    continue;
                };
                let min_x = (x0.min(x1).min(x2).floor() as i32).max(0);
                let max_x = (x0.max(x1).max(x2).ceil() as i32).min(width - 1);
                let min_y = (y0.min(y1).min(y2).floor() as i32).max(0);
                let max_y = (y0.max(y1).max(y2).ceil() as i32).min(height - 1);
                if min_x > max_x || min_y > max_y {
                    continue;
                }
                let area = (x1 - x0) * (y2 - y0) - (y1 - y0) * (x2 - x0);
                if area.abs() < 1e-6 {
                    continue;
                }
                for py in min_y..=max_y {
                    for px in min_x..=max_x {
                        let qx = px as f32 + 0.5;
                        let qy = py as f32 + 0.5;
                        let w0 = ((x1 - qx) * (y2 - qy) - (y1 - qy) * (x2 - qx)) / area;
                        let w1 = ((x2 - qx) * (y0 - qy) - (y2 - qy) * (x0 - qx)) / area;
                        let w2 = 1.0 - w0 - w1;
                        if w0 >= 0.0 && w1 >= 0.0 && w2 >= 0.0 {
                            let cell = &mut mask[py as usize * width_u + px as usize];
                            if *cell == 0 {
                                *cell = 1;
                                covered += 1;
                            }
                        }
                    }
                }
            }
        }
        covered
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity() -> [f32; 16] {
        let mut matrix = [0.0f32; 16];
        matrix[0] = 1.0;
        matrix[5] = 1.0;
        matrix[10] = 1.0;
        matrix[15] = 1.0;
        matrix
    }

    #[test]
    fn bad_inputs_return_minus_one() {
        let set = GlassSet::new();
        assert_eq!(set.rasterize(&identity(), 0, 4), -1);
        assert_eq!(set.rasterize(&identity(), 4, -1), -1);
        let mut broken = identity();
        broken[0] = f32::NAN;
        assert_eq!(set.rasterize(&broken, 4, 4), -1);
    }

    #[test]
    fn no_glass_returns_zero() {
        let set = GlassSet::new();
        assert_eq!(set.rasterize(&identity(), 8, 8), 0);
    }

    #[test]
    fn one_ndc_triangle_covers_its_pixels_and_no_depth_test_means_union() {
        let mut set = GlassSet::new();
        // Screen-space triangle (apex top, base bottom) in NDC, w = 1.
        let triangle = [-1.0f32, -1.0, 0.0, 1.0, -1.0, 0.0, 0.0, 1.0, 0.0];
        set.replace_section(1, &triangle);
        let single = set.rasterize(&identity(), 8, 8);
        // Rows 4..7 are inside the triangle; see the CPU model below.
        assert!(single > 0 && single < 64, "coverage {single}");
        // The same triangle twice (overlap) must not double-count.
        let mut doubled = triangle.to_vec();
        doubled.extend_from_slice(&triangle);
        set.replace_section(1, &doubled);
        assert_eq!(set.rasterize(&identity(), 8, 8), single);
        // A triangle fully outside the viewport contributes nothing.
        set.replace_section(2, &[2.0, 2.0, 0.0, 3.0, 2.0, 0.0, 3.0, 3.0, 0.0]);
        assert_eq!(set.rasterize(&identity(), 8, 8), single);
    }

    #[test]
    fn triangle_counts_track_replace_remove_and_clear() {
        let mut set = GlassSet::new();
        set.replace_section(1, &[0.0; 18]);
        set.replace_section(2, &[0.0; 9]);
        assert_eq!(set.triangle_count(), 3);
        assert_eq!(set.section_count(), 2);
        assert!(set.remove_section(1));
        assert_eq!(set.triangle_count(), 1);
        set.clear();
        assert_eq!(set.triangle_count(), 0);
        assert_eq!(set.section_count(), 0);
    }

    #[test]
    fn the_translucent_opt_in_is_explicit() {
        let mut set = GlassSet::new();
        assert!(!set.collects_translucent());
        set.set_collect_translucent(true);
        assert!(set.collects_translucent());
    }
}
