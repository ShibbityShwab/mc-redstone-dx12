//! W4.10 LabPBR material store: the block-id table, the per-section 16³ grids and the GPU-ready
//! snapshot the G-buffer's `t5..t9` structured buffers read.
//!
//! The oracle keeps three separate CPU stores in `jni_bridge_p5.cpp`: the block table
//! (`gBlockMaterials`), the per-node 16³ grids (`gSectionMaterials`) and the GPU mirrors
//! (`gMaterialGpu`). The Rust port keeps one [`MaterialStore`] and maintains the GPU snapshot
//! (table, table hash, flags, flat grids, section hash) incrementally in place — the same layouts
//! the oracle produces in `uploadMaterialTableGpu`/`uploadSectionGridsGpu`, but with one
//! authoritative copy instead of four that can drift.
//!
//! Mutations touch only what changed: a table update rebuilds the table, flags and table hash
//! (never the per-section grids); an existing section's grid update patches that section's 4096
//! cells in place; adding/removing a section splices that section's cells and re-hashes the
//! section table. This replaces the earlier whole-snapshot rebuild inside every `set_grid`, which
//! visited `sections * 4096` cells per uploaded section (the measured material snapshot storm:
//! 15.95 billion cell visits in one session, see `docs/audits-2026-12-20/dx12-perf-audit.md`).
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
//!   classifier's input), bit 3 marks foliage for the opt-in G-buffer, and bits 4..7 carry the
//!   explicit [`OpticalClass`] code shared with Java and `rt_path_trace.hlsl` (P-022a).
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
/// Foliage/cutout leaf flag consumed by the opt-in G-buffer (`GBUF_MATERIAL_FLAG_FOLIAGE`).
pub const FLAG_FOLIAGE: u32 = 8;
/// First flag bit of the explicit four-bit optical class (P-022a).
pub const OPTICAL_CLASS_SHIFT: u32 = 4;
/// Mask of the explicit four-bit optical class in the material flags word.
pub const OPTICAL_CLASS_MASK: u32 = 0xF;

/// Explicit optical class carried in material-table flag bits 4..7. The numeric codes are the
/// shared Java/native/shader contract; keep them in step with
/// `BlockMaterialLibrary.OpticalClass` and the `RT_PATH_OPTICAL_*` shader macros.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OpticalClass {
    /// Missing/legacy class bits with no legacy glass flag, or a non-vanilla/unsupported block.
    Unknown = 0,
    /// Ordinary opaque blocks (stone, wood, torch, ...).
    Opaque = 1,
    /// Source water.
    Water = 2,
    /// Flowing water (the 26.4 water block's non-source fluid state).
    FlowingWater = 3,
    /// Clear glass and glass panes.
    Glass = 4,
    /// Stained glass/panes and tinted glass.
    StainedGlass = 5,
    /// Ice family.
    Ice = 6,
    /// Leaves and CUTOUT/CUTOUT_MIPPED vegetation.
    LeavesCutout = 7,
}

impl OpticalClass {
    /// Decode a four-bit class code; out-of-range codes (8..15) are [`OpticalClass::Unknown`].
    pub const fn from_code(code: u32) -> Self {
        match code & OPTICAL_CLASS_MASK {
            0 => Self::Unknown,
            1 => Self::Opaque,
            2 => Self::Water,
            3 => Self::FlowingWater,
            4 => Self::Glass,
            5 => Self::StainedGlass,
            6 => Self::Ice,
            7 => Self::LeavesCutout,
            _ => Self::Unknown,
        }
    }

    /// Decode a material flags word. Class code 0 with legacy `FLAG_GLASS` means glass so tables
    /// produced before the explicit class nibble existed keep their glass classification.
    pub const fn from_flags(flags: u32) -> Self {
        let code = (flags >> OPTICAL_CLASS_SHIFT) & OPTICAL_CLASS_MASK;
        if code == 0 && (flags & FLAG_GLASS) != 0 {
            return Self::Glass;
        }
        Self::from_code(code)
    }

    /// The four-bit code stored in the material flags word.
    pub const fn code(self) -> u32 {
        self as u32
    }

    /// The class bits ready to OR into the low flag byte.
    pub const fn flag_bits(self) -> u32 {
        self.code() << OPTICAL_CLASS_SHIFT
    }

    /// Whether this class is transmissive in the primary dielectric transport branch.
    pub const fn is_dielectric(self) -> bool {
        matches!(
            self,
            Self::Water | Self::FlowingWater | Self::Glass | Self::StainedGlass | Self::Ice
        )
    }
}

/// The multiply-shift constant both hashes use (`2654435761u`).
const HASH_MULTIPLIER: u32 = 2_654_435_761;

/// One block table row.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BlockMaterial {
    /// The Java block-id hash (string hash of the registry key).
    pub block_id: u32,
    /// Linear albedo (`LabPBR` base colour average).
    pub rgb: [f32; 3],
    /// Sidecar, foliage and explicit optical-class flags; see [`OpticalClass`].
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

    /// Whether this row carries the opt-in G-buffer foliage flag.
    pub const fn is_foliage(&self) -> bool {
        self.flags & FLAG_FOLIAGE != 0
    }

    /// The explicit optical class decoded from [`BlockMaterial::flags`].
    pub const fn optical_class(&self) -> OpticalClass {
        OpticalClass::from_flags(self.flags)
    }
}

/// The GPU-ready snapshot of the material store.
///
/// All arrays are in the layouts the G-buffer shader declares; counts are the SRV element counts.
/// The store keeps this current incrementally on every mutation: table fields change on table
/// updates, grid fields on grid updates. The bytes are identical to a full rebuild of the same
/// logical state.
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
    /// The keys of `grids` in ascending order: the snapshot's section-major order and the
    /// section hash's grid indices.
    section_nodes: Vec<i64>,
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
            self.rebuild_table();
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
        self.rebuild_table();
        true
    }

    /// Replace one node's grid (`dx12RtSectionMaterials`); `ids` must be 4096 entries.
    pub fn set_grid(&mut self, node: i64, ids: &[i32]) -> bool {
        if ids.len() < GRID_CELLS {
            return false;
        }
        match self.grids.get_mut(&node) {
            Some(grid) => {
                for (destination, id) in grid.iter_mut().zip(&ids[..GRID_CELLS]) {
                    *destination = *id as u32;
                }
                let index = self
                    .section_nodes
                    .binary_search(&node)
                    .expect("grid key is listed in section_nodes");
                let cells = self.grids.get(&node).expect("grid key exists");
                self.snapshot.grids[index * GRID_CELLS..(index + 1) * GRID_CELLS]
                    .copy_from_slice(cells);
            }
            None => {
                let cells = ids[..GRID_CELLS]
                    .iter()
                    .map(|id| *id as u32)
                    .collect::<Vec<_>>();
                let index = match self.section_nodes.binary_search(&node) {
                    Ok(_) => unreachable!("grid without section_nodes entry"),
                    Err(index) => index,
                };
                self.section_nodes.insert(index, node);
                self.grids.insert(node, cells);
                let at = index * GRID_CELLS;
                self.snapshot
                    .grids
                    .splice(at..at, self.grids[&node].iter().copied());
                self.snapshot.grid_sections = self.section_nodes.len() as u32;
                self.snapshot.grid_cells = (self.section_nodes.len() * GRID_CELLS) as u32;
                // The section hash is a power-of-two open-addressed table whose slot count is
                // published in the snapshot (`sectionHashSlots`) and masked by the shaders. Grow
                // it with the section count: a fixed 4096 slots filled up at 4096 live sections
                // and the next section insertion spun forever (live client hung at section grids:
                // 4096). Keeping the load factor <= 0.5 makes absence probes terminate too.
                self.snapshot.section_hash_slots = Self::rebuild_section_hash(
                    &self.section_nodes,
                    &mut self.snapshot.section_hash,
                );
            }
        }
        self.bump_revision();
        redstone_diag::counter!("rt.material.rebuild.cells").add(GRID_CELLS as u64);
        true
    }

    /// Drop one node's grid (`dx12RtRemoveSection` / scene reset).
    pub fn remove_grid(&mut self, node: i64) -> bool {
        if self.grids.remove(&node).is_none() {
            return false;
        }
        let index = self
            .section_nodes
            .binary_search(&node)
            .expect("grid key is listed in section_nodes");
        self.section_nodes.remove(index);
        let at = index * GRID_CELLS;
        self.snapshot.grids.drain(at..at + GRID_CELLS);
        let sections = self.section_nodes.len();
        self.snapshot.grid_sections = sections as u32;
        self.snapshot.grid_cells = (sections * GRID_CELLS) as u32;
        if sections == 0 {
            self.snapshot.section_hash.clear();
            self.snapshot.section_hash_slots = 0;
        } else {
            self.snapshot.section_hash_slots =
                Self::rebuild_section_hash(&self.section_nodes, &mut self.snapshot.section_hash);
        }
        self.bump_revision();
        redstone_diag::counter!("rt.material.rebuild.cells").add(GRID_CELLS as u64);
        true
    }

    /// Clear the table and every grid (scene reset).
    pub fn clear(&mut self) {
        self.rows.clear();
        self.grids.clear();
        self.section_nodes.clear();
        self.revision = self.revision.wrapping_add(1);
        self.snapshot = MaterialSnapshot {
            revision: self.revision,
            ..MaterialSnapshot::default()
        };
        redstone_diag::counter!("rt.materials.revision").inc();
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

    /// The explicit optical class for `block_id` (`Unknown` when the row is missing).
    pub fn optical_class(&self, block_id: u32) -> OpticalClass {
        self.lookup_row(block_id)
            .map_or(OpticalClass::Unknown, BlockMaterial::optical_class)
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

    /// Bump the store revision and keep the snapshot's revision in lockstep.
    fn bump_revision(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        self.snapshot.revision = self.revision;
        redstone_diag::counter!("rt.materials.revision").inc();
    }

    /// Rebuild only the table-derived snapshot fields (table, hash, flags, counts).
    ///
    /// The grid arrays, section counts and section hash are untouched: table uploads happen once
    /// per session and must not copy a single section cell.
    fn rebuild_table(&mut self) {
        let mut table = Vec::new();
        let mut flags = Vec::new();
        let mut table_hash = Vec::new();
        let mut glass_rows = 0u32;
        let mut table_hash_slots = 0u32;
        if !self.rows.is_empty() {
            table_hash_slots = TABLE_HASH_SLOTS as u32;
            table = Vec::with_capacity(self.rows.len() * 4);
            flags = Vec::with_capacity(self.rows.len());
            table_hash = vec![0; TABLE_HASH_SLOTS * 4];
            for (row_index, row) in self.rows.iter().enumerate() {
                table.push(row.block_id);
                table.push(row.rgb[0].to_bits());
                table.push(row.rgb[1].to_bits());
                table.push(row.rgb[2].to_bits());
                flags.push(row.flags);
                if row.is_glass() {
                    glass_rows += 1;
                }
                // The table hash is built last so the first row wins on a duplicate id.
                let mut slot =
                    row.block_id.wrapping_mul(HASH_MULTIPLIER) as usize & (TABLE_HASH_SLOTS - 1);
                loop {
                    let entry = &mut table_hash[slot * 4..slot * 4 + 4];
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
        let snapshot = &mut self.snapshot;
        snapshot.table = table;
        snapshot.table_hash = table_hash;
        snapshot.flags = flags;
        snapshot.table_rows = self.rows.len() as u32;
        snapshot.flag_count = self.rows.len() as u32;
        snapshot.table_hash_slots = table_hash_slots;
        snapshot.glass_rows = glass_rows;
        self.bump_revision();
    }

    /// Rebuild the section hash from the sorted section nodes. Returns the power-of-two slot count
    /// (>= [`SECTION_HASH_SLOTS`], at least twice the node count so a full table is impossible).
    fn rebuild_section_hash(nodes: &[i64], section_hash: &mut Vec<u32>) -> u32 {
        let mut slots = SECTION_HASH_SLOTS;
        while slots < nodes.len().saturating_mul(2) {
            slots = slots
                .checked_mul(2)
                .expect("material section hash slot count overflow");
        }
        section_hash.clear();
        section_hash.resize(slots * 4, 0);
        for (index, node) in nodes.iter().enumerate() {
            let lo = (*node as u64 & 0xFFFF_FFFF) as u32;
            let hi = (*node as u64 >> 32) as u32;
            let mut slot = (lo ^ hi.wrapping_mul(HASH_MULTIPLIER)) as usize & (slots - 1);
            loop {
                let entry = &mut section_hash[slot * 4..slot * 4 + 4];
                if entry[3] == 0 {
                    entry[0] = lo;
                    entry[1] = hi;
                    entry[2] = index as u32;
                    entry[3] = 1;
                    break;
                }
                slot = (slot + 1) & (slots - 1);
            }
        }
        slots as u32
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

    /// The pre-incremental whole-snapshot rebuild, kept here as the byte-for-byte oracle the
    /// incremental store must match after every add, replace, table swap and remove.
    fn full_rebuild_reference(
        rows: &[BlockMaterial],
        grids: &HashMap<i64, Vec<u32>>,
    ) -> MaterialSnapshot {
        let mut snapshot = MaterialSnapshot {
            table_rows: rows.len() as u32,
            flag_count: rows.len() as u32,
            ..MaterialSnapshot::default()
        };
        if !rows.is_empty() {
            snapshot.table_hash_slots = TABLE_HASH_SLOTS as u32;
            snapshot.table = Vec::with_capacity(rows.len() * 4);
            snapshot.flags = Vec::with_capacity(rows.len());
            snapshot.table_hash = vec![0; TABLE_HASH_SLOTS * 4];
            for (row_index, row) in rows.iter().enumerate() {
                snapshot.table.push(row.block_id);
                snapshot.table.push(row.rgb[0].to_bits());
                snapshot.table.push(row.rgb[1].to_bits());
                snapshot.table.push(row.rgb[2].to_bits());
                snapshot.flags.push(row.flags);
                if row.is_glass() {
                    snapshot.glass_rows += 1;
                }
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
        if !grids.is_empty() {
            let mut nodes = grids.keys().copied().collect::<Vec<_>>();
            nodes.sort_unstable();
            snapshot.grid_sections = nodes.len() as u32;
            snapshot.grid_cells = (nodes.len() * GRID_CELLS) as u32;
            snapshot.section_hash_slots = SECTION_HASH_SLOTS as u32;
            snapshot.grids = Vec::with_capacity(grids.len() * GRID_CELLS);
            snapshot.section_hash = vec![0; SECTION_HASH_SLOTS * 4];
            for (index, node) in nodes.iter().enumerate() {
                snapshot
                    .grids
                    .extend_from_slice(grids.get(node).expect("key listed above"));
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
        snapshot
    }

    fn without_revision(mut snapshot: MaterialSnapshot) -> MaterialSnapshot {
        snapshot.revision = 0;
        snapshot
    }

    fn assert_matches_full_rebuild(
        store: &MaterialStore,
        rows: &[BlockMaterial],
        grids: &HashMap<i64, Vec<u32>>,
    ) {
        let expected = full_rebuild_reference(rows, grids);
        let actual = without_revision(store.snapshot().clone());
        assert_eq!(
            actual,
            expected,
            "incremental snapshot differs from a full rebuild (sections={})",
            grids.len()
        );
        assert_eq!(store.snapshot().revision, store.revision());
    }

    fn row(block_id: u32, rgb: [f32; 3], flags: u32) -> BlockMaterial {
        BlockMaterial {
            block_id,
            rgb,
            flags,
        }
    }

    #[test]
    fn incremental_updates_match_a_full_rebuild_through_add_replace_and_remove() {
        let mut store = MaterialStore::new();
        let mut rows = vec![
            row(7, [0.5, 0.25, 0.125], 0),
            row(9, [0.1, 0.2, 0.3], 4),
            row(7, [0.9, 0.9, 0.9], 6),
        ];
        assert!(store.set_table(
            &[7, 9, 7],
            &[0.5, 0.25, 0.125, 0.1, 0.2, 0.3, 0.9, 0.9, 0.9],
            &[0, 4, 6]
        ));
        let mut grids: HashMap<i64, Vec<u32>> = HashMap::new();
        assert_matches_full_rebuild(&store, &rows, &grids);

        // Add sections out of node order so insertion happens at the front, middle and back.
        for (node, cell, id) in [
            (section_node(32, 0, 0), 1, 9),
            (section_node(-16, 0, 0), 2, 7),
            (section_node(0, 0, 0), 4095, 9),
            (section_node(16, 16, 32), 3, 7),
        ] {
            let ids = ids_with(cell, id);
            assert!(store.set_grid(node, &ids));
            grids.insert(
                node,
                ids.iter().map(|value| *value as u32).collect::<Vec<_>>(),
            );
            assert_matches_full_rebuild(&store, &rows, &grids);
        }

        // Replace an existing middle section's grid in place.
        let middle = section_node(-16, 0, 0);
        let replacement = ids_with(17, 9);
        assert!(store.set_grid(middle, &replacement));
        grids.insert(
            middle,
            replacement.iter().map(|value| *value as u32).collect(),
        );
        assert_matches_full_rebuild(&store, &rows, &grids);

        // Removing the middle section shifts the later grid indices and hash entries.
        assert!(store.remove_grid(middle));
        grids.remove(&middle);
        assert_matches_full_rebuild(&store, &rows, &grids);

        // Removing the first (sorted) section and the last covers both ends of the splice.
        let first = section_node(-16, 0, 0);
        let last = section_node(32, 0, 0);
        assert!(store.remove_grid(last));
        grids.remove(&last);
        assert_matches_full_rebuild(&store, &rows, &grids);
        assert!(!store.remove_grid(first), "already removed");
        assert_matches_full_rebuild(&store, &rows, &grids);

        // Replacing the table must not alter any grid, section count or section hash.
        let grids_before = store.snapshot().grids.clone();
        let section_hash_before = store.snapshot().section_hash.clone();
        rows = vec![row(1, [1.0, 0.0, 0.5], 1), row(2, [0.25, 0.75, 1.0], 4)];
        assert!(store.set_table(&[1, 2], &[1.0, 0.0, 0.5, 0.25, 0.75, 1.0], &[1, 4]));
        assert_eq!(store.snapshot().grids, grids_before);
        assert_eq!(store.snapshot().section_hash, section_hash_before);
        assert_matches_full_rebuild(&store, &rows, &grids);

        // Clearing empties every field and the next insert starts from a clean snapshot.
        store.clear();
        rows.clear();
        grids.clear();
        assert_matches_full_rebuild(&store, &rows, &grids);
        let ids = ids_with(9, 2);
        assert!(store.set_grid(section_node(0, 16, 0), &ids));
        grids.insert(
            section_node(0, 16, 0),
            ids.iter().map(|value| *value as u32).collect(),
        );
        assert_matches_full_rebuild(&store, &rows, &grids);
    }

    #[test]
    fn a_grid_update_does_not_rebuild_the_table_or_other_sections() {
        let mut store = MaterialStore::new();
        assert!(store.set_table(
            &[5, 8, 13],
            &[0.1, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8, 0.9],
            &[0, 4, 2]
        ));
        assert!(store.set_grid(section_node(0, 0, 0), &ids_with(0, 5)));
        assert!(store.set_grid(section_node(16, 0, 0), &ids_with(1, 8)));
        let table_before = store.snapshot().table.clone();
        let table_hash_before = store.snapshot().table_hash.clone();
        let flags_before = store.snapshot().flags.clone();
        let first_section_before = store.snapshot().grids[..GRID_CELLS].to_vec();
        let revision_before = store.revision();

        // Updating the second section must not copy the first section or the table arrays.
        let ids = ids_with(4095, 13);
        assert!(store.set_grid(section_node(16, 0, 0), &ids));
        assert_eq!(store.snapshot().table, table_before);
        assert_eq!(store.snapshot().table_hash, table_hash_before);
        assert_eq!(store.snapshot().flags, flags_before);
        assert_eq!(
            &store.snapshot().grids[..GRID_CELLS],
            &first_section_before[..]
        );
        assert_eq!(store.grid(section_node(16, 0, 0)).expect("grid")[4095], 13);
        assert_eq!(store.revision(), revision_before + 1);
        assert_eq!(store.snapshot().revision, store.revision());
        // Duplicate ids still resolve to the first row in the hash table.
        assert_eq!(store.lookup_row(5).expect("row").rgb, [0.1, 0.2, 0.3]);
    }

    #[test]
    fn hash_entries_stay_consistent_after_every_incremental_grid_change() {
        let mut store = MaterialStore::new();
        assert!(store.set_table(&[7, 9, 11, 13, 17], &[0.1; 15], &[0, 4, 0, 4, 0]));
        let nodes = [
            section_node(48, 0, 0),
            section_node(-32, 0, 0),
            section_node(0, 0, 0),
            section_node(16, 0, -16),
            section_node(-16, 16, 16),
        ];
        for (index, node) in nodes.iter().enumerate() {
            assert!(store.set_grid(*node, &ids_with(index * 100, 7)));
            // Every inserted node is reachable from its oracle hash slot and points at the
            // section's current sorted index.
            let mut sorted = store.section_nodes.clone();
            sorted.sort_unstable();
            for (expected_index, expected_node) in sorted.iter().enumerate() {
                let lo = (*expected_node as u64 & 0xFFFF_FFFF) as u32;
                let hi = (*expected_node as u64 >> 32) as u32;
                let mut slot =
                    (lo ^ hi.wrapping_mul(HASH_MULTIPLIER)) as usize & (SECTION_HASH_SLOTS - 1);
                let mut found = None;
                for _ in 0..SECTION_HASH_SLOTS {
                    let entry = &store.snapshot().section_hash[slot * 4..slot * 4 + 4];
                    if entry[3] == 0 {
                        break;
                    }
                    if entry[0] == lo && entry[1] == hi {
                        found = Some(entry[2] as usize);
                        break;
                    }
                    slot = (slot + 1) & (SECTION_HASH_SLOTS - 1);
                }
                assert_eq!(
                    found,
                    Some(expected_index),
                    "node {expected_node} hash index after inserting {node}"
                );
                assert_eq!(
                    &store.snapshot().grids
                        [expected_index * GRID_CELLS..(expected_index + 1) * GRID_CELLS],
                    store.grid(*expected_node).expect("grid"),
                    "grid slice order must follow sorted nodes"
                );
            }
        }
        // Removing a front section renumbers every remaining hash entry and keeps probes valid.
        assert!(store.remove_grid(nodes[1]));
        let sorted = store.section_nodes.clone();
        for (expected_index, expected_node) in sorted.iter().enumerate() {
            let lo = (*expected_node as u64 & 0xFFFF_FFFF) as u32;
            let hi = (*expected_node as u64 >> 32) as u32;
            let mut slot =
                (lo ^ hi.wrapping_mul(HASH_MULTIPLIER)) as usize & (SECTION_HASH_SLOTS - 1);
            let mut found = None;
            for _ in 0..SECTION_HASH_SLOTS {
                let entry = &store.snapshot().section_hash[slot * 4..slot * 4 + 4];
                if entry[3] == 0 {
                    break;
                }
                if entry[0] == lo && entry[1] == hi {
                    found = Some(entry[2] as usize);
                    break;
                }
                slot = (slot + 1) & (SECTION_HASH_SLOTS - 1);
            }
            assert_eq!(found, Some(expected_index));
        }
    }

    #[test]
    fn duplicate_ids_after_an_incremental_table_replacement_point_at_the_first_row() {
        let mut store = MaterialStore::new();
        assert!(store.set_table(&[7], &[0.1, 0.2, 0.3], &[0]));
        assert!(store.set_grid(0, &ids_with(0, 7)));
        let grids_before = store.snapshot().grids.clone();
        assert!(store.set_table(
            &[7, 7, 9, 7],
            &[0.6, 0.5, 0.4, 0.9, 0.8, 0.7, 0.2, 0.3, 0.4, 0.0, 0.0, 0.0],
            &[0, 4, 0, 4]
        ));
        assert_eq!(store.snapshot().grids, grids_before);
        assert_eq!(store.lookup_row(7).expect("row").rgb, [0.6, 0.5, 0.4]);
        let slot = 7u32.wrapping_mul(HASH_MULTIPLIER) as usize & (TABLE_HASH_SLOTS - 1);
        assert_eq!(
            &store.snapshot().table_hash[slot * 4..slot * 4 + 4],
            &[7, 0, 0, 1]
        );
        // 9 goes into the next free slot after the colliding chain, not over the first row.
        let mut probe = 9u32.wrapping_mul(HASH_MULTIPLIER) as usize & (TABLE_HASH_SLOTS - 1);
        while store.snapshot().table_hash[probe * 4] != 9 {
            assert_eq!(store.snapshot().table_hash[probe * 4 + 3], 1);
            probe = (probe + 1) & (TABLE_HASH_SLOTS - 1);
        }
        assert_eq!(store.snapshot().table_hash[probe * 4 + 1], 2);
    }

    #[test]
    fn optical_class_codes_and_flag_bits_are_the_shared_contract() {
        let classes = [
            (OpticalClass::Unknown, 0u32),
            (OpticalClass::Opaque, 1),
            (OpticalClass::Water, 2),
            (OpticalClass::FlowingWater, 3),
            (OpticalClass::Glass, 4),
            (OpticalClass::StainedGlass, 5),
            (OpticalClass::Ice, 6),
            (OpticalClass::LeavesCutout, 7),
        ];
        for (class, code) in classes {
            assert_eq!(class.code(), code);
            assert_eq!(class.flag_bits(), code << OPTICAL_CLASS_SHIFT);
            assert_eq!(OpticalClass::from_code(code), class);
            assert_eq!(OpticalClass::from_flags(class.flag_bits()), class);
        }
        for invalid in 8..16 {
            assert_eq!(OpticalClass::from_code(invalid), OpticalClass::Unknown);
        }
        assert!(OpticalClass::Water.is_dielectric());
        assert!(OpticalClass::FlowingWater.is_dielectric());
        assert!(OpticalClass::Glass.is_dielectric());
        assert!(OpticalClass::StainedGlass.is_dielectric());
        assert!(OpticalClass::Ice.is_dielectric());
        assert!(!OpticalClass::Opaque.is_dielectric());
        assert!(!OpticalClass::LeavesCutout.is_dielectric());
        assert!(!OpticalClass::Unknown.is_dielectric());

        // Legacy rows without class bits keep the old bit-2 glass meaning.
        assert_eq!(
            OpticalClass::from_flags(FLAG_SPECULAR | FLAG_GLASS),
            OpticalClass::Glass
        );
        // Explicit class bits win over the legacy glass bit.
        assert_eq!(
            OpticalClass::from_flags(FLAG_GLASS | OpticalClass::StainedGlass.flag_bits()),
            OpticalClass::StainedGlass
        );
        // Foliage stays bit 3 and never collides with the class nibble.
        assert_eq!(FLAG_FOLIAGE, 8);
        let flags =
            FLAG_NORMAL | FLAG_SPECULAR | FLAG_FOLIAGE | OpticalClass::LeavesCutout.flag_bits();
        assert_eq!(
            flags & OPTICAL_CLASS_MASK << OPTICAL_CLASS_SHIFT,
            flags & 0xF0
        );
        assert_eq!(OpticalClass::from_flags(flags), OpticalClass::LeavesCutout);
        assert_eq!(flags & FLAG_FOLIAGE, FLAG_FOLIAGE);
    }

    #[test]
    fn the_store_decodes_explicit_optical_classes_per_row() {
        let mut store = MaterialStore::new();
        let flags = [
            OpticalClass::Opaque.flag_bits(),
            OpticalClass::Water.flag_bits(),
            OpticalClass::FlowingWater.flag_bits(),
            OpticalClass::Glass.flag_bits() | FLAG_GLASS,
            OpticalClass::StainedGlass.flag_bits() | FLAG_GLASS,
            OpticalClass::Ice.flag_bits(),
            OpticalClass::LeavesCutout.flag_bits() | FLAG_FOLIAGE,
        ];
        assert!(store.set_table(
            &[1, 2, 3, 4, 5, 6, 7],
            &[0.5; 21],
            &[
                flags[0] as i32,
                flags[1] as i32,
                flags[2] as i32,
                flags[3] as i32,
                flags[4] as i32,
                flags[5] as i32,
                flags[6] as i32,
            ]
        ));
        for (index, expected) in [
            OpticalClass::Opaque,
            OpticalClass::Water,
            OpticalClass::FlowingWater,
            OpticalClass::Glass,
            OpticalClass::StainedGlass,
            OpticalClass::Ice,
            OpticalClass::LeavesCutout,
        ]
        .into_iter()
        .enumerate()
        {
            let id = index as u32 + 1;
            assert_eq!(store.optical_class(id), expected, "row {id}");
            assert_eq!(store.lookup_row(id).expect("row").optical_class(), expected);
        }
        assert_eq!(store.optical_class(99), OpticalClass::Unknown);
        assert!(store.is_glass(4) && store.is_glass(5) && !store.is_glass(6));
        assert!(store.lookup_row(7).expect("row").is_foliage());
        assert_eq!(
            store.snapshot().glass_rows,
            2,
            "glass rows are still bit-2 rows"
        );
    }

    #[test]
    fn section_hash_grows_past_the_old_4096_cap_instead_of_spinning() {
        // Regression: live client reached "section grids: 4096" and then hung forever on the next
        // unique section because the fixed 4096-slot open-addressed hash had no empty slot.
        let mut store = MaterialStore::new();
        assert!(store.set_table(&[7], &[0.5, 0.5, 0.5], &[0]));
        for i in 0..4100i32 {
            let node = section_node(i * 16, 0, 0);
            assert!(store.set_grid(node, &ids_with(0, 7)), "insert section {i}");
        }
        assert_eq!(store.section_count(), 4100);
        let snapshot = store.snapshot();
        assert_eq!(snapshot.grid_sections, 4100);
        assert!(snapshot.section_hash_slots >= 8192);
        assert_eq!(
            snapshot.section_hash.len(),
            snapshot.section_hash_slots as usize * 4
        );
        let slots = snapshot.section_hash_slots as usize;
        assert_eq!(
            snapshot
                .section_hash
                .chunks(4)
                .filter(|entry| entry[3] == 1)
                .count(),
            4100
        );
        // Both ends of the old capacity boundary remain findable through the shader's probe.
        for i in [0i32, 4095, 4096, 4099] {
            let node = section_node(i * 16, 0, 0);
            let lo = node as u64 as u32;
            let hi = (node as u64 >> 32) as u32;
            let mut slot = (lo ^ hi.wrapping_mul(HASH_MULTIPLIER)) as usize & (slots - 1);
            let mut found = None;
            for _ in 0..slots {
                let entry = &snapshot.section_hash[slot * 4..slot * 4 + 4];
                if entry[3] == 0 {
                    break;
                }
                if entry[0] == lo && entry[1] == hi {
                    found = Some(entry[2]);
                    break;
                }
                slot = (slot + 1) & (slots - 1);
            }
            assert_eq!(found, Some(i as u32), "section {i} hashed");
            assert_eq!(store.material_at(i * 16, 0, 0), 7);
        }
        // Removal also rebuilds with the grown slot count and remains probeable.
        assert!(store.remove_grid(section_node(4099 * 16, 0, 0)));
        let after = store.snapshot();
        assert_eq!(after.grid_sections, 4099);
        assert!(after.section_hash_slots >= 8192);
        assert_eq!(
            after
                .section_hash
                .chunks(4)
                .filter(|entry| entry[3] == 1)
                .count(),
            4099
        );
    }
}
