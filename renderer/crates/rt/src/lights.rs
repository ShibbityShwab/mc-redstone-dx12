//! W4.10 block lights: the 256-light packed store and the camera-centred 16³ candidate grid
//! (`native/src/rtx_lights.h`), plus the exact radiance GPU payload (`uploadRadianceLights`).
//!
//! Java's `RtxLightCollector` pushes `count` records of 8 floats through `dx12RtxLightsSet`:
//! `(x, y, z, r, g, b, intensity, range)`. The radiance pass does **not** iterate every light per
//! pixel; it looks up its own 8-block cell in a 16³ grid around the camera and tests at most
//! [`CELL_CAP`] candidates. The grid is rebuilt on the CPU when the camera moves
//! (`rtxLightsBuildGrid`) and uploaded with the light list (`uploadRadianceLights`).
//!
//! Buffer layouts (both structured, exactly the shader's declarations):
//!
//! * `LightData` — 2 `float4` per light: `(pos.xyz, range)`, `(rgb, intensity)`; the buffer is
//!   `256 * 2 * 4` floats = 8 KiB, zero-filled beyond `count`.
//! * `LightGrid` — `[0, 4096)` per-cell counts, then `4096 * 24` candidate light indices, i.e.
//!   `4096 + 98304` u32 = 400 KiB.
//!
//! `PassParams.w` (the stale-index guard the shader reads) is written by the Java driver from
//! `dx12RtxLightsCount`, so the count returned by the ABI is the number this store holds.

/// Maximum stored lights (`kRtxMaxLights`).
pub const MAX_LIGHTS: usize = 256;

/// Floats per packed Java light (`kRtxFloatsPerLight`).
pub const FLOATS_PER_LIGHT: usize = 8;

/// Blocks per grid cell (`kRtxCellSize`).
pub const CELL_SIZE: i32 = 8;

/// Cells per axis (`kRtxGridCells`).
pub const GRID_CELLS: i32 = 16;

/// Grid span in blocks (`kRtxGridSpan`).
pub const GRID_SPAN: i32 = GRID_CELLS * CELL_SIZE;

/// Candidates stored per cell (`kRtxCellCap`).
pub const CELL_CAP: usize = 24;

/// Total cells (`16³`).
pub const GRID_COUNT: usize = (GRID_CELLS * GRID_CELLS * GRID_CELLS) as usize;

/// `LightGrid` index of the first candidate slot (`kRadGridIndexBase`).
pub const GRID_INDEX_BASE: usize = GRID_COUNT;

/// `LightGrid` u32 count.
pub const GRID_UINTS: usize = GRID_INDEX_BASE + GRID_COUNT * CELL_CAP;

/// `LightData` float count (2 `float4` per light).
pub const DATA_FLOATS: usize = MAX_LIGHTS * 2 * 4;

/// `LightData` size in bytes.
pub const DATA_BYTES: u64 = (DATA_FLOATS * 4) as u64;

/// `LightGrid` size in bytes.
pub const GRID_BYTES: u64 = (GRID_UINTS * 4) as u64;

/// The CPU block-light store (`gRtxLightData`/`gRtxLightCount`/`gRtxLightsNative*`).
#[derive(Debug, Clone)]
pub struct LightStore {
    enabled: bool,
    max: i32,
    data: Vec<f32>,
    count: usize,
    /// Monotonic content revision. Bumped only when the stored light list actually changes so
    /// repeating the same `set` every frame does not invalidate the grid/upload cache.
    revision: u64,
}

impl Default for LightStore {
    fn default() -> Self {
        Self::new()
    }
}

impl LightStore {
    /// An empty, disabled store.
    pub fn new() -> Self {
        Self {
            enabled: false,
            max: 0,
            data: vec![0.0; MAX_LIGHTS * FLOATS_PER_LIGHT],
            count: 0,
            revision: 0,
        }
    }

    /// `dx12RtxLightsConfigure`: feature switch + optional cap (0 = [`MAX_LIGHTS`]).
    ///
    /// Returns `true` when the configuration changed (the caller logs once like the oracle).
    pub fn configure(&mut self, enabled: bool, max: i32) -> bool {
        if self.enabled == enabled && self.max == max {
            return false;
        }
        self.enabled = enabled;
        self.max = max;
        if !enabled {
            self.clear();
        }
        true
    }

    /// Whether the feature is enabled.
    pub const fn enabled(&self) -> bool {
        self.enabled
    }

    /// The pushed cap (0 = default [`MAX_LIGHTS`]).
    pub const fn max(&self) -> i32 {
        self.max
    }

    /// The effective cap.
    pub fn cap(&self) -> usize {
        if self.max > 0 && self.max < MAX_LIGHTS as i32 {
            self.max as usize
        } else {
            MAX_LIGHTS
        }
    }

    /// `dx12RtxLightsSet`: replace the packed list; returns the number stored.
    ///
    /// A disabled store keeps its data (`jni_bridge_p5.cpp:844`), and `count = 0` clears it. The
    /// Java array is always `MAX_LIGHTS * 8` long, so the caller passes `count` explicitly.
    pub fn set(&mut self, count: i32, packed: &[f32]) -> usize {
        if !self.enabled {
            return 0;
        }
        let limit = self.cap();
        let wanted = usize::try_from(count.max(0)).unwrap_or(0).min(limit);
        let available = packed.len() / FLOATS_PER_LIGHT;
        let stored = wanted.min(available);
        if stored == 0 {
            self.clear();
            return 0;
        }
        let floats = stored * FLOATS_PER_LIGHT;
        let incoming = &packed[..floats];
        if self.count == stored && self.data[..floats] == *incoming {
            return stored;
        }
        self.data[..floats].copy_from_slice(incoming);
        self.count = stored;
        self.revision = self.revision.wrapping_add(1);
        stored
    }

    /// `rtxLightsClear`: drop every light.
    pub fn clear(&mut self) {
        if self.count == 0 && self.data.iter().all(|value| *value == 0.0) {
            return;
        }
        self.count = 0;
        self.data.fill(0.0);
        self.revision = self.revision.wrapping_add(1);
    }

    /// Stored lights (`gRtxLightCount`).
    pub const fn count(&self) -> usize {
        self.count
    }

    /// Monotonic content revision for upload-cache invalidation.
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    /// The packed light records.
    pub fn data(&self) -> &[f32] {
        &self.data
    }

    /// Rebuild the camera-centred candidate grid and the two radiance payloads
    /// (`rtxLightsBuildGrid` + `uploadRadianceLights`).
    ///
    /// `camera` is the world-space camera position. Returns `None` when the feature is off or the
    /// list is empty (the caller leaves the zeroed buffers bound and reports `lights=0`).
    pub fn build_grid(&self, camera: [f32; 3]) -> Option<LightPayload> {
        if !self.enabled || self.count == 0 {
            return None;
        }
        let mut payload = LightPayload::default();
        self.build_grid_into(camera, &mut payload);
        Some(payload)
    }

    /// Cache key for the packed light list and camera-centred grid at `camera`.
    ///
    /// The camera is quantised to its exact IEEE-754 bit pattern rather than a coarse cell: the
    /// shader computes the lookup cell from the exact `CameraPos` uniform, so a coarser key would
    /// return a stale grid near a cell boundary. A stationary camera therefore hits; any movement
    /// that can change the grid (or the shader's lookup) misses.
    pub fn grid_key(&self, camera: [f32; 3]) -> Option<LightGridKey> {
        if !self.enabled || self.count == 0 {
            return None;
        }
        Some(LightGridKey::new(self.revision, camera))
    }

    /// Rebuild `payload` in place, reusing its `data`/`grid` allocations.
    ///
    /// The output is byte-identical to [`Self::build_grid`]; the caller must only invoke this
    /// while the store is enabled and non-empty.
    fn build_grid_into(&self, camera: [f32; 3], payload: &mut LightPayload) {
        let count = self.count;
        let data = &mut payload.data;
        if data.len() != DATA_FLOATS {
            data.resize(DATA_FLOATS, 0.0);
        }
        data.fill(0.0);
        for (index, light) in self.data[..count * FLOATS_PER_LIGHT]
            .chunks_exact(FLOATS_PER_LIGHT)
            .enumerate()
        {
            let out = &mut data[index * 8..index * 8 + 8];
            out[0] = light[0];
            out[1] = light[1];
            out[2] = light[2];
            out[3] = if light[7] > 0.0 { light[7] } else { 8.0 };
            out[4] = light[3];
            out[5] = light[4];
            out[6] = light[5];
            out[7] = light[6];
        }

        // The grid is written straight into its final layout: `[0, GRID_COUNT)` counts followed
        // by `GRID_COUNT * CELL_CAP` candidate indices. This replaces the two temporary Vecs and
        // the copy that used to join them.
        let grid = &mut payload.grid;
        if grid.len() != GRID_UINTS {
            grid.resize(GRID_UINTS, 0);
        }
        grid.fill(0);
        let mut stored = 0u32;
        for (light_index, light) in self.data[..count * FLOATS_PER_LIGHT]
            .chunks_exact(FLOATS_PER_LIGHT)
            .enumerate()
        {
            let range = if light[7] > 0.0 { light[7] } else { 8.0 };
            let origin = [camera[0], camera[1], camera[2]];
            let cell_of = |value: f32, axis: usize| -> i32 {
                let local = value - origin[axis] + 0.5 * GRID_SPAN as f32;
                (local / CELL_SIZE as f32).floor() as i32
            };
            let cx0 = cell_of(light[0] - range, 0);
            let cx1 = cell_of(light[0] + range, 0);
            let cy0 = cell_of(light[1] - range, 1);
            let cy1 = cell_of(light[1] + range, 1);
            let cz0 = cell_of(light[2] - range, 2);
            let cz1 = cell_of(light[2] + range, 2);
            for cz in cz0..=cz1 {
                for cy in cy0..=cy1 {
                    for cx in cx0..=cx1 {
                        let Some(cell) = cell_index(cx, cy, cz) else {
                            continue;
                        };
                        let at = grid[cell] as usize;
                        if at >= CELL_CAP {
                            continue;
                        }
                        grid[GRID_INDEX_BASE + cell * CELL_CAP + at] = light_index as u32;
                        grid[cell] = (at + 1) as u32;
                        stored += 1;
                    }
                }
            }
        }
        payload.count = count as u32;
        payload.stored = stored;
    }
}

/// Cache key for one packed light upload.
///
/// A key changes when the light-store content revision changes, when the exact camera position
/// changes, or when the grid layout parameters compiled into this build change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LightGridKey {
    /// [`LightStore::revision`] the payload was built from.
    pub revision: u64,
    /// Exact camera-position bits (see [`LightStore::grid_key`] for why this is not coarser).
    pub camera_bits: [u32; 3],
    /// Grid cells per axis.
    pub cells: i32,
    /// Blocks per grid cell.
    pub cell_size: i32,
    /// Candidate capacity per cell.
    pub cell_cap: usize,
    /// First candidate-index word in `LightGrid`.
    pub index_base: usize,
}

impl LightGridKey {
    /// Build the key for `revision` and the exact camera position `camera`.
    pub fn new(revision: u64, camera: [f32; 3]) -> Self {
        Self {
            revision,
            camera_bits: [
                camera[0].to_bits(),
                camera[1].to_bits(),
                camera[2].to_bits(),
            ],
            cells: GRID_CELLS,
            cell_size: CELL_SIZE,
            cell_cap: CELL_CAP,
            index_base: GRID_INDEX_BASE,
        }
    }
}

/// Reusable CPU payload cache for the path-trace light upload.
///
/// The buffers are allocated once and rebuilt in place only when [`LightStore::grid_key`]
/// changes. While the store is empty/disabled the cache reports `None` without rebuilding or
/// allocating, which is the `lights=0` fast path.
#[derive(Debug, Default)]
pub struct LightGridCache {
    payload: LightPayload,
    key: Option<LightGridKey>,
    rebuilds: u64,
    hits: u64,
}

impl LightGridCache {
    /// An empty cache with no payload allocations.
    pub fn new() -> Self {
        Self::default()
    }

    /// The most recently built payload. Its `count` is zero while the store is empty.
    pub fn payload(&self) -> &LightPayload {
        &self.payload
    }

    /// Key of the payload currently held, or `None` while the store is empty/disabled.
    pub fn key(&self) -> Option<LightGridKey> {
        self.key
    }

    /// Number of times the cache actually rebuilt the payload.
    pub fn rebuilds(&self) -> u64 {
        self.rebuilds
    }

    /// Number of refreshes that reused the cached payload.
    pub fn hits(&self) -> u64 {
        self.hits
    }

    /// Drop the cached key so the next non-empty refresh rebuilds in place.
    pub fn invalidate(&mut self) {
        self.key = None;
    }

    /// Refresh the cached payload for `store` at `camera`.
    ///
    /// Returns the current upload key when the store is enabled and non-empty; `None` is the
    /// zero-light fast path (no rebuild, no allocation, and [`Self::payload`] reports `count = 0`).
    pub fn refresh(&mut self, store: &LightStore, camera: [f32; 3]) -> Option<LightGridKey> {
        let Some(key) = store.grid_key(camera) else {
            self.key = None;
            if self.payload.count != 0 || self.payload.stored != 0 {
                self.payload.count = 0;
                self.payload.stored = 0;
            }
            return None;
        };
        if self.key == Some(key) {
            self.hits += 1;
            return Some(key);
        }
        store.build_grid_into(camera, &mut self.payload);
        self.key = Some(key);
        self.rebuilds += 1;
        redstone_diag::counter!("rt.lights.rebuilds").inc();
        Some(key)
    }
}

/// The two radiance uploads plus the counters the evidence line reports.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LightPayload {
    /// `LightData` floats (2 `float4` per light, zero beyond `count`).
    pub data: Vec<f32>,
    /// `LightGrid` uints (counts then candidate indices).
    pub grid: Vec<u32>,
    /// Number of lights (`PassParams.w` on the Java side).
    pub count: u32,
    /// Number of `(light, cell)` entries written (`gridStored` in the oracle log).
    pub stored: u32,
}

/// Linear cell index `(cy*16 + cz)*16 + cx`, or `None` outside the grid (`rtxCellIndex`).
pub fn cell_index(cx: i32, cy: i32, cz: i32) -> Option<usize> {
    if cx < 0 || cy < 0 || cz < 0 || cx >= GRID_CELLS || cy >= GRID_CELLS || cz >= GRID_CELLS {
        return None;
    }
    Some(((cy * GRID_CELLS + cz) * GRID_CELLS + cx) as usize)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn light(x: f32, y: f32, z: f32, range: f32) -> [f32; FLOATS_PER_LIGHT] {
        [x, y, z, 1.0, 0.5, 0.25, 0.8, range]
    }

    fn store_with(lights: &[[f32; FLOATS_PER_LIGHT]]) -> LightStore {
        let mut store = LightStore::new();
        assert!(store.configure(true, 0));
        let packed = lights.concat();
        assert_eq!(store.set(lights.len() as i32, &packed), lights.len());
        store
    }

    #[test]
    fn the_store_respects_the_cap_and_the_disable_switch() {
        let mut store = LightStore::new();
        assert!(!store.enabled());
        let lights = vec![light(0.0, 0.0, 0.0, 8.0); 8];
        let packed = lights.concat();
        assert_eq!(store.set(8, &packed), 0, "disabled store ignores data");
        assert!(store.configure(true, 4));
        assert_eq!(store.cap(), 4);
        assert_eq!(store.set(8, &packed), 4, "cap clamps the count");
        assert_eq!(store.count(), 4);
        // Disabling clears.
        assert!(store.configure(false, 4));
        assert_eq!(store.count(), 0);
        // A zero count clears; the cleared list builds no payload.
        assert!(store.configure(true, 0));
        assert_eq!(store.set(0, &packed), 0);
        assert!(store.build_grid([0.0; 3]).is_none());
    }

    #[test]
    fn the_radiance_payload_is_the_two_float4_layout() {
        let store = store_with(&[light(10.0, 2.0, 11.0, 12.0)]);
        let payload = store.build_grid([8.0, 0.0, 8.0]).expect("payload");
        assert_eq!(payload.count, 1);
        assert_eq!(payload.data.len(), DATA_FLOATS);
        assert_eq!(
            &payload.data[0..8],
            &[10.0, 2.0, 11.0, 12.0, 1.0, 0.5, 0.25, 0.8]
        );
        assert!(payload.data[8..].iter().all(|value| *value == 0.0));
        assert_eq!(payload.grid.len(), GRID_UINTS);
        assert!(payload.stored > 0);
        // The light is at (10,2,11), camera (8,0,8), range 12: the cell of the light's own
        // position must contain its index 0.
        let cell = cell_index(
            ((10.0f32 - 8.0 + 0.5 * 128.0) / 8.0).floor() as i32,
            ((2.0f32 - 0.0 + 0.5 * 128.0) / 8.0).floor() as i32,
            ((11.0f32 - 8.0 + 0.5 * 128.0) / 8.0).floor() as i32,
        )
        .expect("light cell");
        assert!(payload.grid[cell] >= 1);
        assert_eq!(payload.grid[GRID_INDEX_BASE + cell * CELL_CAP], 0);
    }

    #[test]
    fn the_grid_is_camera_centred_and_clipped_to_the_span() {
        // A light at the camera position lights the 3x3x3 cells around it.
        let store = store_with(&[light(8.0, 0.0, 8.0, 8.0)]);
        let payload = store.build_grid([8.0, 0.0, 8.0]).expect("payload");
        let centre = cell_index(7, 8, 7).expect("centre cell");
        assert_eq!(payload.grid[centre], 1, "one light in the centre cell");
        assert_eq!(payload.stored, 27, "3x3x3 cells around the camera");
        // A light far outside the 128-block span stores nothing (all cells clip).
        let far = store_with(&[light(1_000.0, 0.0, 1_000.0, 4.0)]);
        let payload = far.build_grid([0.0; 3]).expect("payload");
        assert_eq!(payload.stored, 0);
        assert!(payload.grid[..GRID_COUNT].iter().all(|count| *count == 0));
    }

    #[test]
    fn the_cell_cap_truncates_candidates() {
        // 30 lights at the same point exceed the 24-candidate cap in one cell.
        let lights = vec![light(8.0, 0.0, 8.0, 0.5); 30];
        let store = store_with(&lights);
        let payload = store.build_grid([8.0, 0.0, 8.0]).expect("payload");
        let centre = cell_index(7, 8, 7).expect("centre");
        assert_eq!(payload.grid[centre], CELL_CAP as u32);
        // range 0.5 spans two cells per axis (8 cells), each capped at 24 candidates.
        assert_eq!(payload.stored, 8 * CELL_CAP as u32);
    }

    #[test]
    fn the_grid_index_matches_the_oracle_order() {
        assert_eq!(cell_index(0, 0, 0), Some(0));
        assert_eq!(cell_index(1, 0, 0), Some(1));
        assert_eq!(cell_index(0, 0, 1), Some(16));
        assert_eq!(cell_index(0, 1, 0), Some(256));
        assert_eq!(cell_index(15, 15, 15), Some(GRID_COUNT - 1));
        assert_eq!(cell_index(-1, 0, 0), None);
        assert_eq!(cell_index(16, 0, 0), None);
    }

    #[test]
    fn the_light_revision_changes_only_with_content() {
        let mut store = LightStore::new();
        let tag = store.revision();
        assert!(store.configure(true, 0));
        assert_eq!(
            store.revision(),
            tag,
            "enabling alone changes no light data"
        );
        let first = light(1.0, 2.0, 3.0, 8.0);
        let second = light(4.0, 5.0, 6.0, 9.0);
        let packed = first;
        assert_eq!(store.set(1, &packed), 1);
        let after_first = store.revision();
        assert_ne!(after_first, tag);
        assert_eq!(store.set(1, &packed), 1);
        assert_eq!(
            store.revision(),
            after_first,
            "repeating the same packed list must not invalidate the upload cache"
        );
        assert_eq!(store.set(1, &second), 1);
        let after_second = store.revision();
        assert_ne!(
            after_second, after_first,
            "changed light data is a new revision"
        );
        assert_eq!(store.set(0, &[]), 0);
        let after_clear = store.revision();
        assert_ne!(
            after_clear, after_second,
            "clearing the list is a new revision"
        );
        assert_eq!(store.set(0, &[]), 0);
        assert_eq!(
            store.revision(),
            after_clear,
            "clearing an empty list is a no-op"
        );
        assert_eq!(store.set(1, &packed), 1);
        let after_refill = store.revision();
        assert_ne!(after_refill, after_clear);
        assert!(store.configure(false, 0));
        assert_ne!(
            store.revision(),
            after_refill,
            "disabling clears the list and invalidates the cache"
        );
        let disabled = store.revision();
        assert!(!store.configure(false, 0));
        assert!(store.configure(true, 0));
        assert_eq!(
            store.revision(),
            disabled,
            "re-enabling an empty list changes no data"
        );
    }

    #[test]
    fn the_grid_cache_reuses_buffers_until_revision_or_camera_changes() {
        let store = store_with(&[light(10.0, 2.0, 11.0, 12.0)]);
        let camera = [8.0, 0.0, 8.0];
        let mut cache = LightGridCache::new();
        let key = cache.refresh(&store, camera).expect("non-empty key");
        assert_eq!(key, store.grid_key(camera).expect("key"));
        assert_eq!(cache.rebuilds(), 1);
        assert_eq!(cache.hits(), 0);
        let data_ptr = cache.payload().data.as_ptr();
        let grid_ptr = cache.payload().grid.as_ptr();
        let expected = store.build_grid(camera).expect("reference payload");
        assert_eq!(cache.payload(), &expected);

        assert_eq!(cache.refresh(&store, camera), Some(key));
        assert_eq!(
            cache.rebuilds(),
            1,
            "same revision and camera reuse the payload"
        );
        assert_eq!(cache.hits(), 1);
        assert_eq!(cache.payload().data.as_ptr(), data_ptr);
        assert_eq!(cache.payload().grid.as_ptr(), grid_ptr);

        // A camera change invalidates the grid, and the rebuild reuses the same allocations.
        let moved = cache.refresh(&store, [8.5, 0.0, 8.0]).expect("moved key");
        assert_ne!(moved, key);
        assert_eq!(moved.camera_bits[0], 8.5f32.to_bits());
        assert_eq!(cache.rebuilds(), 2);
        assert_eq!(cache.payload().data.as_ptr(), data_ptr);
        assert_eq!(cache.payload().grid.as_ptr(), grid_ptr);
        assert_eq!(
            cache.payload(),
            &store.build_grid([8.5, 0.0, 8.0]).expect("moved reference")
        );

        // A one-ULP camera change is a distinct key: the grid is built from exact f32 input.
        let close = f32::from_bits(8.5f32.to_bits() + 1);
        let ulp = cache.refresh(&store, [close, 0.0, 8.0]).expect("ulp key");
        assert_ne!(ulp, moved);

        // Moving back is a miss again, because the cache holds the last payload only.
        assert_eq!(cache.refresh(&store, camera), Some(key));
        assert_eq!(cache.rebuilds(), 4);
    }

    #[test]
    fn the_grid_cache_misses_when_the_light_revision_changes() {
        let mut store = store_with(&[light(10.0, 2.0, 11.0, 12.0)]);
        let camera = [8.0, 0.0, 8.0];
        let mut cache = LightGridCache::new();
        let first = cache.refresh(&store, camera).expect("first key");
        assert_eq!(cache.refresh(&store, camera), Some(first));
        assert_eq!(cache.rebuilds(), 1);
        assert_eq!(cache.hits(), 1);

        // Same content again: the store revision stays put and the cache still hits.
        let packed = store.data()[..FLOATS_PER_LIGHT].to_vec();
        assert_eq!(store.set(1, &packed), 1);
        assert_eq!(cache.refresh(&store, camera), Some(first));
        assert_eq!(cache.rebuilds(), 1);
        assert_eq!(cache.hits(), 2);

        // Different content (only the range changes) invalidates the grid.
        assert_eq!(store.set(1, &light(10.0, 2.0, 11.0, 4.0)), 1);
        let second = cache.refresh(&store, camera).expect("second key");
        assert_ne!(second.revision, first.revision);
        assert_eq!(cache.rebuilds(), 2);
        assert_eq!(
            cache.payload(),
            &store.build_grid(camera).expect("rebuilt reference")
        );

        // Changing the count is a revision change too.
        assert_eq!(
            store.set(
                2,
                &[light(10.0, 2.0, 11.0, 4.0), light(9.0, 1.0, 9.0, 4.0)].concat()
            ),
            2
        );
        let third = cache.refresh(&store, camera).expect("third key");
        assert_ne!(third.revision, second.revision);
        assert_eq!(cache.rebuilds(), 3);
        assert_eq!(cache.payload().count, 2);
    }

    #[test]
    fn the_grid_cache_zero_light_path_neither_builds_nor_allocates() {
        let mut store = LightStore::new();
        let camera = [0.0, 0.0, 0.0];
        let mut cache = LightGridCache::new();
        assert_eq!(
            cache.refresh(&store, camera),
            None,
            "disabled store fast path"
        );
        assert_eq!(cache.rebuilds(), 0);
        assert_eq!(cache.payload().count, 0);
        assert!(cache.payload().data.is_empty());
        assert!(cache.payload().grid.is_empty());

        assert!(store.configure(true, 0));
        assert_eq!(cache.refresh(&store, camera), None, "zero lights fast path");
        assert_eq!(cache.rebuilds(), 0);
        assert!(cache.payload().data.is_empty());
        assert!(cache.payload().grid.is_empty());

        // Populate, then clear: the cached allocation is retained but no new build happens and
        // the payload reports count/stored = 0 so the caller's upload takes the empty path.
        store.set(1, &light(1.0, 2.0, 3.0, 8.0));
        assert!(cache.refresh(&store, camera).is_some());
        assert_eq!(cache.rebuilds(), 1);
        let data_capacity = cache.payload().data.capacity();
        let grid_capacity = cache.payload().grid.capacity();
        store.set(0, &[]);
        assert_eq!(cache.refresh(&store, camera), None);
        assert_eq!(cache.rebuilds(), 1, "clearing does not rebuild the grid");
        assert_eq!(cache.payload().count, 0);
        assert_eq!(cache.payload().stored, 0);
        assert_eq!(cache.payload().data.capacity(), data_capacity);
        assert_eq!(cache.payload().grid.capacity(), grid_capacity);
        // The stale buffers are never uploaded while empty; refilling rebuilds in place.
        store.set(1, &light(1.0, 2.0, 3.0, 8.0));
        assert!(cache.refresh(&store, camera).is_some());
        assert_eq!(cache.rebuilds(), 2);
        assert_eq!(cache.payload().count, 1);
        assert_eq!(cache.payload().data.capacity(), data_capacity);
        assert_eq!(cache.payload().grid.capacity(), grid_capacity);
    }

    #[test]
    fn the_grid_key_pins_the_layout_and_exact_camera() {
        let base = LightGridKey::new(7, [1.0, 2.0, 3.0]);
        assert_eq!(base.cells, 16);
        assert_eq!(base.cell_size, 8);
        assert_eq!(base.cell_cap, 24);
        assert_eq!(base.index_base, 4096);
        assert_eq!(
            base.camera_bits,
            [1.0f32.to_bits(), 2.0f32.to_bits(), 3.0f32.to_bits()]
        );
        assert_ne!(
            base,
            LightGridKey::new(8, [1.0, 2.0, 3.0]),
            "revision changed"
        );
        assert_ne!(
            base,
            LightGridKey::new(7, [f32::from_bits(1.0f32.to_bits() + 1), 2.0, 3.0]),
            "one-ULP camera change"
        );
        assert_ne!(
            base,
            LightGridKey::new(7, [1.0, 2.0, 4.0]),
            "camera cell changed"
        );
    }
}
