//! W4.10 LabPBR material store: the block-id table, the per-section 16³ grids and the GPU-ready
//! snapshot the G-buffer's `t5..t9` structured buffers read.
//!
//! The oracle keeps three separate CPU stores in `jni_bridge_p5.cpp`: the block table
//! (`gBlockMaterials`), the per-node 16³ grids (`gSectionMaterials`) and the GPU mirrors
//! (`gMaterialGpu`). The Rust port keeps one [`MaterialStore`] and derives the GPU snapshot
//! (table, table hash, flags, flat grids, section hash) from it on every mutation — the same
//! rebuild the oracle performs in `uploadMaterialTableGpu`/`uploadSectionGridsGpu`, but with one
//! authoritative copy instead of four that can drift.
//!
//! # Layouts (identical to `jni_bridge_p5.cpp` and the oracle G-buffer shader)
//!
//! * **table** — one `uint4` per row: `(blockId, r, g, b)` where the colour words are `f32` bits.
//! * **table hash** — `2048` `uint4` slots: `(blockId, row, 0, valid)`; `slot = id * 2654435761 &
//!   2047`, linear probing stopped by `valid == 0`.
//! * **grids** — `4096` `u32` cells per section, section-major in the store's sorted-node order.
//!   Cell index `(ly * 16 + lz) * 16 + lx`, i.e. the Java `ids` array order.
//! * **section hash** — `4096` `uint4` slots: `(nodeLo, nodeHi, gridIndex, valid)`; the node is
//!   `SectionPos.asLong` = `x<<42 | z<<20 | y` (22/22/20 bits). The same split the G-buffer shader
//!   recomputes from the world position: `lo = (z22<<20)|y20`, `hi = (x22<<10)|(z22>>12)`.
//! * **flags** — one `u32` per table row; bit 2 marks a glass-like block (the translucent
//!   classifier's input) and bit 3 marks foliage/cutout leaves (the G-buffer's material class 1).
//!
//! Empty stores are legal: the G-buffer binds 1-element zero buffers and sets the counts to 0, so
//! the shader's lookup is skipped exactly like the oracle's `gMaterialRows == 0` guard.

use std::collections::HashMap;

/// Cells in one section's material grid (16³).
pub const GRID_CELLS: usize = 4096;

/// Block-table hash slots (`kSectionHashSlotCount`/`tableHashSlots` in the oracle).
pub const TABLE_HASH_SLOTS: usize = 2048;

/// Section hash slots (`kSectionHashSlotCount`, `jni_bridge_p5.cpp:1121`).
pub const SECTION_HASH_SLOTS: usize = 4096;

/// LabPBR sidecar flag: bit 0 = `_n` map, bit 1 = `_s` map, bit 2 = glass-like.
pub const FLAG_NORMAL: u32 = 1;
/// LabPBR specular sidecar flag.
pub const FLAG_SPECULAR: u32 = 2;
/// Glass-like block flag (`rtx_material_probe.h`'s `flags & 4`).
pub const FLAG_GLASS: u32 = 4;
/// Foliage/cutout leaves flag (the Java `BlockMaterialLibrary` bit 3); the G-buffer turns it into
/// AMD's material id 1 for Ray Regeneration.
pub const FLAG_FOLIAGE: u32 = 8;

/// The multiply-shift constant both hashes use (`2654435761u`).
const HASH_MULTIPLIER: u32 = 2_654_435_761;

/// One block table row.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BlockMaterial {
    /// The Java block-id hash (string hash of the registry key).
    pub block_id: u32,
    /// Linear albedo (`LabPBR` base colour average).
    pub rgb: [f32; 3],
    /// Sidecar flags; see [`FLAG_GLASS`].
    pub flags: u32,
}

impl BlockMaterial {
    /// A row with no sidecars.
    pub const fn opaque(block_id: u32, rgb: [f32; 3]) -> Self {
        Self {
            block_id,
            rgb,
            flags: 0,
        }
    }

    /// Whether this row is glass-like.
    pub const fn is_glass(&self) -> bool {
        self.flags & FLAG_GLASS != 0
    }

    /// Whether this row is foliage/cutout leaves.
    pub const fn is_foliage(&self) -> bool {
        self.flags & FLAG_FOLIAGE != 0
    }
}

/// The GPU-ready snapshot of the material store.
///
/// All arrays are in the layouts the G-buffer shader declares; counts are the SRV element counts.
/// The store rebuilds this on every mutation (the oracle rebuilds both GPU mirrors on upload too).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MaterialSnapshot {
    /// Monotonic revision of the store that produced this snapshot.
    pub revision: u64,
    /// Table rows (`uint4`).
    pub table: Vec<u32>,
    /// Table hash (`uint4` × [`TABLE_HASH_SLOTS`]).
    pub table_hash: Vec<u32>,
    /// Per-row flags (`u32`).
    pub flags: Vec<u32>,
    /// Flat grids (`u32` × sections × [`GRID_CELLS`]).
    pub grids: Vec<u32>,
    /// Section hash (`uint4` × [`SECTION_HASH_SLOTS`]).
    pub section_hash: Vec<u32>,
    /// Table row count.
    pub table_rows: u32,
    /// Table hash slots (0 when no table is uploaded).
    pub table_hash_slots: u32,
    /// Grid section count.
    pub grid_sections: u32,
    /// Grid cells (`grid_sections * 4096`).
    pub grid_cells: u32,
    /// Section hash slots (0 when no grids are uploaded).
    pub section_hash_slots: u32,
    /// Flag rows.
    pub flag_count: u32,
    /// Rows with [`FLAG_GLASS`] set.
    pub glass_rows: u32,
}

impl MaterialSnapshot {
    /// Whether the shader's LabPBR lookup can run (all four resources and both hashes exist).
    pub fn is_usable(&self) -> bool {
        self.table_rows > 0
            && self.table_hash_slots > 0
            && self.grid_sections > 0
            && self.section_hash_slots > 0
    }
}

/// A borrowed material view for one G-buffer frame.
#[derive(Debug, Clone, Copy)]
pub struct MaterialView<'a> {
    /// Table `uint4` words.
    pub table: &'a [u32],
    /// Table hash words.
    pub table_hash: &'a [u32],
    /// Per-row flags.
    pub flags: &'a [u32],
    /// Flat grid cells.
    pub grids: &'a [u32],
    /// Section hash words.
    pub section_hash: &'a [u32],
    /// Snapshot revision.
    pub revision: u64,
    /// Table row count.
    pub table_rows: u32,
    /// Table hash slots.
    pub table_hash_slots: u32,
    /// Grid section count.
    pub grid_sections: u32,
    /// Grid cells.
    pub grid_cells: u32,
    /// Section hash slots.
    pub section_hash_slots: u32,
    /// Flag rows.
    pub flag_count: u32,
    /// Glass rows.
    pub glass_rows: u32,
}

impl MaterialView<'_> {
    /// Whether the shader's LabPBR lookup can run.
    pub fn is_usable(&self) -> bool {
        self.table_rows > 0
            && self.table_hash_slots > 0
            && self.grid_sections > 0
            && self.section_hash_slots > 0
    }
}

/// The CPU material store: the block table plus every node's 16³ grid.
#[derive(Debug, Default)]
pub struct MaterialStore {
    rows: Vec<BlockMaterial>,
    /// Cell ids per node (`SectionPos.asLong`), each exactly [`GRID_CELLS`] entries.
    grids: HashMap<i64, Vec<u32>>,
    snapshot: MaterialSnapshot,
    revision: u64,
    /// One-shot evidence latch for the first grid self-check.
    logged_self_check: bool,
}

impl MaterialStore {
    /// An empty store.
    pub fn new() -> Self {
        Self::default()
    }

    /// Replace the block table (`dx12RtxMaterialsSet`).
    ///
    /// Short arrays are rejected (the oracle returns without changing state when the JNI arrays
    /// are shorter than `count`); duplicate block ids are kept in row order and the hash points at
    /// the first row, like the CPU lookup's linear scan.
    pub fn set_table(&mut self, block_ids: &[i32], rgb: &[f32], flags: &[i32]) -> bool {
        let count = block_ids.len().min(rgb.len() / 3).min(flags.len());
        if count == 0 {
            // The oracle clears the table first, then returns for a non-positive count.
            self.rows.clear();
            self.rebuild();
            return true;
        }
        let mut rows = Vec::with_capacity(count);
        for index in 0..count {
            rows.push(BlockMaterial {
                block_id: block_ids[index] as u32,
                rgb: [rgb[index * 3], rgb[index * 3 + 1], rgb[index * 3 + 2]],
                flags: flags[index] as u32,
            });
        }
        self.rows = rows;
        self.rebuild();
        true
    }

    /// Replace one node's grid (`dx12RtSectionMaterials`); `ids` must be 4096 entries.
    pub fn set_grid(&mut self, node: i64, ids: &[i32]) -> bool {
        if ids.len() < GRID_CELLS {
            return false;
        }
        let cells = ids[..GRID_CELLS]
            .iter()
            .map(|id| *id as u32)
            .collect::<Vec<_>>();
        self.grids.insert(node, cells);
        self.rebuild();
        true
    }

    /// Drop one node's grid (`dx12RtRemoveSection` / scene reset).
    pub fn remove_grid(&mut self, node: i64) -> bool {
        let removed = self.grids.remove(&node).is_some();
        if removed {
            self.rebuild();
        }
        removed
    }

    /// Clear the table and every grid (scene reset).
    pub fn clear(&mut self) {
        self.rows.clear();
        self.grids.clear();
        self.rebuild();
    }

    /// Number of table rows (`dx12RtxMaterialsCount`).
    pub fn table_rows(&self) -> usize {
        self.rows.len()
    }

    /// Number of nodes with a grid (`dx12RtMaterialSections`).
    pub fn section_count(&self) -> usize {
        self.grids.len()
    }

    /// Number of glass rows in the table.
    pub fn glass_rows(&self) -> usize {
        self.rows.iter().filter(|row| row.is_glass()).count()
    }

    /// The store revision (bumped on every mutation).
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    /// The GPU-ready snapshot.
    pub const fn snapshot(&self) -> &MaterialSnapshot {
        &self.snapshot
    }

    /// A borrowed view for one G-buffer frame.
    pub fn view(&self) -> MaterialView<'_> {
        let snapshot = &self.snapshot;
        MaterialView {
            table: &snapshot.table,
            table_hash: &snapshot.table_hash,
            flags: &snapshot.flags,
            grids: &snapshot.grids,
            section_hash: &snapshot.section_hash,
            revision: snapshot.revision,
            table_rows: snapshot.table_rows,
            table_hash_slots: snapshot.table_hash_slots,
            grid_sections: snapshot.grid_sections,
            grid_cells: snapshot.grid_cells,
            section_hash_slots: snapshot.section_hash_slots,
            flag_count: snapshot.flag_count,
            glass_rows: snapshot.glass_rows,
        }
    }

    /// The block-id at a world block position (`dx12RtMaterialAt`); 0 = air/unknown.
    pub fn material_at(&self, x: i32, y: i32, z: i32) -> i32 {
        let node = section_node(x, y, z);
        let Some(grid) = self.grids.get(&node) else {
            return 0;
        };
        grid[cell_index(x, y, z)] as i32
    }

    /// Linear albedo at a world block position (`dx12RtxMaterialAlbedoAt`); `[0,0,0,0]` when the
    /// grid or the table row is missing.
    pub fn albedo_at(&self, x: i32, y: i32, z: i32) -> [f32; 4] {
        let block_id = self.material_at(x, y, z) as u32;
        if block_id == 0 {
            return [0.0; 4];
        }
        match self.lookup_row(block_id) {
            Some(row) => [row.rgb[0], row.rgb[1], row.rgb[2], 1.0],
            None => [0.0; 4],
        }
    }

    /// The row for `block_id` (first match, the CPU oracle's linear scan order).
    pub fn lookup_row(&self, block_id: u32) -> Option<&BlockMaterial> {
        self.rows.iter().find(|row| row.block_id == block_id)
    }

    /// The node's grid, if uploaded.
    pub fn grid(&self, node: i64) -> Option<&[u32]> {
        self.grids.get(&node).map(Vec::as_slice)
    }

    /// Whether `block_id` is a glass-like row.
    pub fn is_glass(&self, block_id: u32) -> bool {
        self.lookup_row(block_id)
            .is_some_and(BlockMaterial::is_glass)
    }

    /// Log the oracle's first grid self-check (`jni_bridge_p5.cpp:1015-1021`) the first time a
    /// non-empty cell is found for a node.
    pub fn log_grid_self_check(&mut self, node: i64) {
        if self.logged_self_check {
            return;
        }
        let Some(grid) = self.grids.get(&node) else {
            return;
        };
        let Some((cell, id)) = grid
            .iter()
            .enumerate()
            .find_map(|(cell, id)| (*id != 0).then_some((cell, *id)))
        else {
            return;
        };
        self.logged_self_check = true;
        let row = self.lookup_row(id);
        redstone_diag::evidence(format!(
            "[rt-materials] grid self-check: node={node} cell={cell} id={id} found={} \
             albedo=({:.3},{:.3},{:.3})",
            u8::from(row.is_some()),
            row.map_or(0.0, |row| row.rgb[0]),
            row.map_or(0.0, |row| row.rgb[1]),
            row.map_or(0.0, |row| row.rgb[2]),
        ));
    }

    fn rebuild(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        let mut snapshot = MaterialSnapshot {
            revision: self.revision,
            table_rows: self.rows.len() as u32,
            flag_count: self.rows.len() as u32,
            ..MaterialSnapshot::default()
        };
        if !self.rows.is_empty() {
            snapshot.table_hash_slots = TABLE_HASH_SLOTS as u32;
            snapshot.table = Vec::with_capacity(self.rows.len() * 4);
            snapshot.flags = Vec::with_capacity(self.rows.len());
            snapshot.table_hash = vec![0; TABLE_HASH_SLOTS * 4];
            for (row_index, row) in self.rows.iter().enumerate() {
                snapshot.table.push(row.block_id);
                snapshot.table.push(row.rgb[0].to_bits());
                snapshot.table.push(row.rgb[1].to_bits());
                snapshot.table.push(row.rgb[2].to_bits());
                snapshot.flags.push(row.flags);
                if row.is_glass() {
                    snapshot.glass_rows += 1;
                }
                // The table hash is built last so the first row wins on a duplicate id.
                let mut slot =
                    row.block_id.wrapping_mul(HASH_MULTIPLIER) as usize & (TABLE_HASH_SLOTS - 1);
                loop {
                    let entry = &mut snapshot.table_hash[slot * 4..slot * 4 + 4];
                    if entry[3] == 0 {
                        entry[0] = row.block_id;
                        entry[1] = row_index as u32;
                        entry[3] = 1;
                        break;
                    }
                    slot = (slot + 1) & (TABLE_HASH_SLOTS - 1);
                }
            }
        }
        if !self.grids.is_empty() {
            let mut nodes = self.grids.keys().copied().collect::<Vec<_>>();
            nodes.sort_unstable();
            snapshot.grid_sections = nodes.len() as u32;
            snapshot.grid_cells = (nodes.len() * GRID_CELLS) as u32;
            snapshot.section_hash_slots = SECTION_HASH_SLOTS as u32;
            snapshot.grids = Vec::with_capacity(self.grids.len() * GRID_CELLS);
            snapshot.section_hash = vec![0; SECTION_HASH_SLOTS * 4];
            for (index, node) in nodes.iter().enumerate() {
                snapshot
                    .grids
                    .extend_from_slice(self.grids.get(node).expect("key listed above"));
                let lo = (*node as u64 & 0xFFFF_FFFF) as u32;
                let hi = (*node as u64 >> 32) as u32;
                let mut slot =
                    (lo ^ hi.wrapping_mul(HASH_MULTIPLIER)) as usize & (SECTION_HASH_SLOTS - 1);
                loop {
                    let entry = &mut snapshot.section_hash[slot * 4..slot * 4 + 4];
                    if entry[3] == 0 {
                        entry[0] = lo;
                        entry[1] = hi;
                        entry[2] = index as u32;
                        entry[3] = 1;
                        break;
                    }
                    slot = (slot + 1) & (SECTION_HASH_SLOTS - 1);
                }
            }
        }
        self.snapshot = snapshot;
        redstone_diag::counter!("rt.materials.revision").inc();
    }
}

/// `SectionPos.asLong` for block coordinates: `x<<42 | z<<20 | y`.
pub fn section_node(x: i32, y: i32, z: i32) -> i64 {
    let sx = x >> 4;
    let sy = y >> 4;
    let sz = z >> 4;
    (((sx & 0x3F_FFFF) as i64) << 42) | (((sz & 0x3F_FFFF) as i64) << 20) | ((sy & 0xF_FFFF) as i64)
}

/// The cell index inside a section grid (`(ly*16 + lz)*16 + lx`, the Java `ids` order).
pub fn cell_index(x: i32, y: i32, z: i32) -> usize {
    let lx = (x & 15) as usize;
    let ly = (y & 15) as usize;
    let lz = (z & 15) as usize;
    (ly * 16 + lz) * 16 + lx
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids_with(cell: usize, id: i32) -> Vec<i32> {
        let mut ids = vec![0i32; GRID_CELLS];
        ids[cell] = id;
        ids
    }

    #[test]
    fn the_section_node_matches_section_pos_as_long() {
        // SectionPos.asLong(1, 2, 3): 1<<42 | 3<<20 | 2.
        assert_eq!(section_node(16, 32, 48), (1i64 << 42) | (3i64 << 20) | 2);
        assert_eq!(section_node(0, 0, 0), 0);
        // Negative sections keep their 22/20-bit two's-complement masks.
        let node = section_node(-1, -1, -1);
        let sx = 0x3F_FFFFi64;
        let sz = 0x3F_FFFFi64;
        let sy = 0xF_FFFFi64;
        assert_eq!(node, (sx << 42) | (sz << 20) | sy);
    }

    #[test]
    fn the_cell_index_is_the_java_ids_order() {
        assert_eq!(cell_index(0, 0, 0), 0);
        assert_eq!(cell_index(1, 0, 0), 1);
        assert_eq!(cell_index(0, 0, 1), 16);
        assert_eq!(cell_index(0, 1, 0), 256);
        assert_eq!(cell_index(15, 15, 15), 4095);
        assert_eq!(cell_index(16, 32, 48), cell_index(0, 0, 0), "cell is local");
    }

    #[test]
    fn the_table_and_hash_are_the_oracle_layout() {
        let mut store = MaterialStore::new();
        assert!(store.set_table(&[7, 9], &[0.5, 0.25, 0.125, 0.1, 0.2, 0.3], &[0, 4]));
        let snapshot = store.snapshot();
        assert_eq!(snapshot.table_rows, 2);
        assert_eq!(snapshot.table_hash_slots, TABLE_HASH_SLOTS as u32);
        assert_eq!(snapshot.glass_rows, 1);
        assert_eq!(snapshot.table[0], 7);
        assert_eq!(snapshot.table[1], 0.5f32.to_bits());
        assert_eq!(snapshot.table[4], 9);
        assert_eq!(snapshot.flags, vec![0, 4]);
        // Both ids are reachable through the 2048-slot hash with the oracle's probe.
        for id in [7u32, 9] {
            let mut slot = id.wrapping_mul(HASH_MULTIPLIER) as usize & (TABLE_HASH_SLOTS - 1);
            let mut found = None;
            for _ in 0..TABLE_HASH_SLOTS {
                let entry = &snapshot.table_hash[slot * 4..slot * 4 + 4];
                if entry[3] == 0 {
                    break;
                }
                if entry[0] == id {
                    found = Some(entry[1]);
                    break;
                }
                slot = (slot + 1) & (TABLE_HASH_SLOTS - 1);
            }
            assert!(found.is_some(), "id {id} not hashed");
        }
        assert!(!MaterialStore::new().snapshot().is_usable());
    }

    #[test]
    fn the_foliage_flag_is_bit_three_and_independent_of_glass() {
        assert_eq!(FLAG_FOLIAGE, 8);
        let leaves = BlockMaterial {
            flags: FLAG_FOLIAGE | FLAG_NORMAL,
            ..BlockMaterial::opaque(7, [0.2, 0.4, 0.1])
        };
        assert!(leaves.is_foliage());
        assert!(!leaves.is_glass());
        let glass = BlockMaterial {
            flags: FLAG_GLASS,
            ..BlockMaterial::opaque(9, [0.1, 0.1, 0.1])
        };
        assert!(glass.is_glass());
        assert!(!glass.is_foliage());
        // A store round-trips the additive bit through the snapshot the G-buffer binds.
        let mut store = MaterialStore::new();
        assert!(store.set_table(&[7], &[0.2, 0.4, 0.1], &[FLAG_FOLIAGE as i32]));
        assert_eq!(store.snapshot().flags, vec![FLAG_FOLIAGE]);
    }

    #[test]
    fn grids_hit_the_world_position_and_the_section_hash() {
        let mut store = MaterialStore::new();
        assert!(store.set_table(&[42], &[0.25, 0.5, 0.75], &[4]));
        assert!(store.set_grid(0, &ids_with(0, 42)));
        assert_eq!(store.material_at(0, 0, 0), 42);
        assert_eq!(store.material_at(15, 0, 0), 0);
        assert_eq!(store.albedo_at(0, 0, 0), [0.25, 0.5, 0.75, 1.0]);
        assert_eq!(store.albedo_at(1, 0, 0), [0.0; 4], "empty cell");
        assert_eq!(store.material_at(16, 0, 0), 0, "other section");
        assert_eq!(store.section_count(), 1);
        assert!(store.is_glass(42));
        let snapshot = store.snapshot();
        assert_eq!(snapshot.grid_cells, GRID_CELLS as u32);
        assert_eq!(snapshot.section_hash_slots, SECTION_HASH_SLOTS as u32);
        // The node 0 entry is reachable at slot 0 (lo = hi = 0 -> slot 0).
        assert_eq!(&snapshot.section_hash[0..4], &[0, 0, 0, 1]);
        // A short grid is rejected like the oracle's `n < 4096` guard.
        assert!(!store.set_grid(1, &[1, 2, 3]));
        assert!(store.set_grid(1, &ids_with(5, 42)));
        assert_eq!(store.section_count(), 2);
        assert!(store.remove_grid(1));
        assert_eq!(store.section_count(), 1);
        assert!(!store.remove_grid(1));
        store.clear();
        assert_eq!(store.table_rows(), 0);
        assert_eq!(store.section_count(), 0);
    }

    #[test]
    fn duplicate_block_ids_resolve_to_the_first_row() {
        let mut store = MaterialStore::new();
        assert!(store.set_table(&[7, 7], &[0.1, 0.2, 0.3, 0.9, 0.8, 0.7], &[0, 4]));
        assert_eq!(store.lookup_row(7).expect("row").rgb, [0.1, 0.2, 0.3]);
        // The hash points at the first row for the same id.
        let snapshot = store.snapshot();
        let slot = 7u32.wrapping_mul(HASH_MULTIPLIER) as usize & (TABLE_HASH_SLOTS - 1);
        assert_eq!(snapshot.table_hash[slot * 4], 7);
        assert_eq!(snapshot.table_hash[slot * 4 + 1], 0);
    }

    #[test]
    fn the_view_matches_the_snapshot() {
        let mut store = MaterialStore::new();
        assert!(store.set_table(&[1], &[1.0, 0.5, 0.25], &[0]));
        assert!(store.set_grid(0, &ids_with(0, 1)));
        let view = store.view();
        assert!(view.is_usable());
        assert_eq!(view.table_rows, 1);
        assert_eq!(view.grid_sections, 1);
        assert_eq!(view.revision, store.revision());
        assert_eq!(view.table, store.snapshot().table);
    }
}
