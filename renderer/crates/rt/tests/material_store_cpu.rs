//! CPU-only contracts for the incremental LabPBR `MaterialStore` snapshot (X-030.1).
//!
//! These tests drive the public API the way the G-buffer and path-trace uploads do: bulk
//! `set_grid` calls interleaved with table replacements, section removals and a clear. After
//! every phase the incremental snapshot must equal a snapshot built from scratch for the same
//! final state (revision aside), and both shader hash tables must resolve every key.

use redstone_rt::materials::{
    GRID_CELLS, MaterialSnapshot, MaterialStore, SECTION_HASH_SLOTS, TABLE_HASH_SLOTS, section_node,
};

/// The multiply-shift constant from the oracle/G-buffer shader contract.
const HASH_MULTIPLIER: u32 = 2_654_435_761;

fn ids_with(cell: usize, id: i32) -> Vec<i32> {
    let mut ids = vec![0i32; GRID_CELLS];
    ids[cell] = id;
    ids
}

fn without_revision(mut snapshot: MaterialSnapshot) -> MaterialSnapshot {
    snapshot.revision = 0;
    snapshot
}

/// Follow the table hash exactly like the shader: `slot = id * 2654435761 & 2047`, linear
/// probing until `valid == 0`, first matching row wins.
fn table_lookup(snapshot: &MaterialSnapshot, id: u32) -> Option<u32> {
    let mut slot = id.wrapping_mul(HASH_MULTIPLIER) as usize & (TABLE_HASH_SLOTS - 1);
    for _ in 0..TABLE_HASH_SLOTS {
        let entry = &snapshot.table_hash[slot * 4..slot * 4 + 4];
        if entry[3] == 0 {
            return None;
        }
        if entry[0] == id {
            return Some(entry[1]);
        }
        slot = (slot + 1) & (TABLE_HASH_SLOTS - 1);
    }
    None
}

/// Follow the section hash like the G-buffer shader: `(lo ^ hi * 2654435761) & 4095` where
/// `lo`/`hi` are the two halves of `SectionPos.asLong`.
fn section_lookup(snapshot: &MaterialSnapshot, node: i64) -> Option<u32> {
    let lo = (node as u64 & 0xFFFF_FFFF) as u32;
    let hi = (node as u64 >> 32) as u32;
    let mut slot = (lo ^ hi.wrapping_mul(HASH_MULTIPLIER)) as usize & (SECTION_HASH_SLOTS - 1);
    for _ in 0..SECTION_HASH_SLOTS {
        let entry = &snapshot.section_hash[slot * 4..slot * 4 + 4];
        if entry[3] == 0 {
            return None;
        }
        if entry[0] == lo && entry[1] == hi {
            return Some(entry[2]);
        }
        slot = (slot + 1) & (SECTION_HASH_SLOTS - 1);
    }
    None
}

#[test]
fn incremental_snapshot_equals_a_fresh_store_and_both_hashes_resolve() {
    let mut store = MaterialStore::new();
    assert!(!store.snapshot().is_usable());
    assert!(store.set_table(
        &[7, 9, 7],
        &[0.5, 0.25, 0.125, 0.1, 0.2, 0.3, 0.9, 0.8, 0.7],
        &[0, 4, 6]
    ));
    assert!(!store.snapshot().is_usable(), "table without grids");

    // Add sections in a deliberately non-sorted order: front, back and middle insertions each
    // move grid slices and renumber the section hash.
    let a = section_node(32, 0, 0);
    let b = section_node(-16, 0, 0);
    let c = section_node(0, 0, 0);
    let d = section_node(16, 0, -16);
    let late = section_node(48, 48, 48);
    assert!(store.set_grid(a, &ids_with(1, 7)));
    assert!(store.set_grid(b, &ids_with(2, 9)));
    assert!(store.set_grid(c, &ids_with(4095, 7)));
    assert!(store.set_grid(d, &ids_with(3, 9)));
    assert!(store.snapshot().is_usable());
    assert_eq!(store.section_count(), 4);

    // Replace one existing section in place; its grid slice changes, the others do not.
    assert!(store.set_grid(b, &ids_with(55, 9)));
    let untouched_a = store.grid(a).expect("grid a").to_vec();
    assert_eq!(store.snapshot().table_rows, 3);
    assert_eq!(
        store.snapshot().glass_rows,
        2,
        "row 1 (flags 4) and the duplicate id-7 row (flags 6) are both glass"
    );
    assert_eq!(store.snapshot().table_hash_slots, TABLE_HASH_SLOTS as u32);
    assert_eq!(
        store.snapshot().section_hash_slots,
        SECTION_HASH_SLOTS as u32
    );

    // Remove the smallest node: every later section's grid index (and hash entry) shifts.
    assert!(store.remove_grid(b));
    assert!(!store.remove_grid(b));
    assert!(store.set_table(
        &[7, 9, 11, 13],
        &[0.6, 0.5, 0.4, 0.2, 0.3, 0.4, 0.1, 0.1, 0.1, 0.9, 0.9, 0.9],
        &[0, 4, 2, 4]
    ));
    assert!(store.set_grid(late, &ids_with(4, 13)));

    // A store built from scratch for the same final state must produce identical bytes.
    let mut fresh = MaterialStore::new();
    assert!(fresh.set_table(
        &[7, 9, 11, 13],
        &[0.6, 0.5, 0.4, 0.2, 0.3, 0.4, 0.1, 0.1, 0.1, 0.9, 0.9, 0.9],
        &[0, 4, 2, 4]
    ));
    let mut final_nodes = vec![a, c, d, late];
    final_nodes.sort_unstable();
    let final_ids = [
        (a, ids_with(1, 7)),
        (c, ids_with(4095, 7)),
        (d, ids_with(3, 9)),
        (late, ids_with(4, 13)),
    ];
    for node in &final_nodes {
        let ids = &final_ids
            .iter()
            .find(|(candidate, _)| candidate == node)
            .expect("grid input")
            .1;
        assert!(fresh.set_grid(*node, ids));
    }

    assert_eq!(store.section_count(), fresh.section_count());
    assert_eq!(
        without_revision(store.snapshot().clone()),
        without_revision(fresh.snapshot().clone()),
        "incremental snapshot must equal a from-scratch build of the same state"
    );
    // Revisions count accepted mutations, so the store that saw replacements/removals is ahead
    // of the fresh one; the snapshot payload (compared above with revisions masked) is identical.
    assert!(store.revision() > fresh.revision());
    let a_index = section_lookup(store.snapshot(), a).expect("section a") as usize;
    assert_eq!(
        &store.snapshot().grids[a_index * GRID_CELLS..(a_index + 1) * GRID_CELLS],
        &untouched_a[..],
        "node a's grid slice moved when node b was removed but its cells were never rewritten"
    );

    // Both shader hash tables resolve every key to the right row / grid index.
    let snapshot = store.snapshot();
    for id in [7u32, 9, 11, 13] {
        assert!(table_lookup(snapshot, id).is_some(), "block id {id}");
    }
    // Duplicate id 7 resolves to the first row (row 0), not the later duplicate.
    assert_eq!(table_lookup(snapshot, 7), Some(0));
    assert_eq!(table_lookup(snapshot, 9), Some(1));
    assert_eq!(table_lookup(snapshot, 11), Some(2));
    assert_eq!(table_lookup(snapshot, 13), Some(3));
    assert_eq!(table_lookup(snapshot, 99), None);
    for (index, node) in final_nodes.iter().enumerate() {
        assert_eq!(section_lookup(snapshot, *node), Some(index as u32));
        let slice = &snapshot.grids[index * GRID_CELLS..(index + 1) * GRID_CELLS];
        assert_eq!(slice, store.grid(*node).expect("grid"));
    }
    assert_eq!(
        section_lookup(snapshot, b),
        None,
        "removed section must not resolve"
    );
    assert_eq!(section_lookup(snapshot, section_node(-48, 0, 0)), None);

    // World lookups still come from the CPU grids and current table.
    assert_eq!(store.material_at(15, 15, 15), 7, "cell 4095 of node c");
    assert_eq!(store.albedo_at(15, 15, 15), [0.6, 0.5, 0.4, 1.0]);
    assert_eq!(store.material_at(0, 0, 0), 0, "cell 0 of node c is empty");
    assert_eq!(store.albedo_at(0, 0, 0), [0.0; 4]);
    assert_eq!(store.material_at(-16, 0, 0), 0, "section b was removed");
}

#[test]
fn clear_and_rebuild_after_clear_keep_the_snapshot_usable_and_consistent() {
    let mut store = MaterialStore::new();
    assert!(store.set_table(&[1, 2], &[0.25, 0.5, 0.75, 0.1, 0.2, 0.3], &[0, 4]));
    assert!(store.set_grid(0, &ids_with(0, 1)));
    assert!(store.snapshot().is_usable());
    let revision_before = store.revision();
    store.clear();
    assert_eq!(store.revision(), revision_before + 1);
    assert_eq!(store.table_rows(), 0);
    assert_eq!(store.section_count(), 0);
    assert!(!store.snapshot().is_usable());
    assert!(store.snapshot().table.is_empty());
    assert!(store.snapshot().table_hash.is_empty());
    assert!(store.snapshot().flags.is_empty());
    assert!(store.snapshot().grids.is_empty());
    assert!(store.snapshot().section_hash.is_empty());
    assert_eq!(store.snapshot().table_hash_slots, 0);
    assert_eq!(store.snapshot().section_hash_slots, 0);
    assert_eq!(store.snapshot().grid_cells, 0);
    assert!(!store.remove_grid(0));

    // A short grid is rejected without changing state or revision.
    let revision = store.revision();
    assert!(!store.set_grid(0, &[1, 2, 3]));
    assert_eq!(store.revision(), revision);
    assert_eq!(store.section_count(), 0);

    // Re-populate after the clear: only the newly added section exists.
    assert!(store.set_grid(section_node(0, 16, 0), &ids_with(9, 2)));
    assert!(store.set_table(&[2], &[0.9, 0.8, 0.7], &[4]));
    let snapshot = store.snapshot();
    assert!(snapshot.is_usable());
    assert_eq!(snapshot.table_rows, 1);
    assert_eq!(snapshot.grid_sections, 1);
    assert_eq!(snapshot.grid_cells, GRID_CELLS as u32);
    assert_eq!(snapshot.glass_rows, 1);
    assert_eq!(table_lookup(snapshot, 2), Some(0));
    assert_eq!(section_lookup(snapshot, section_node(0, 16, 0)), Some(0));
    // ids[9] is world (9, 16, 0): lx=9, ly=0, lz=0 -> (ly*16 + lz)*16 + lx = 9.
    assert_eq!(store.material_at(9, 16, 0), 2);
    assert_eq!(store.albedo_at(9, 16, 0), [0.9, 0.8, 0.7, 1.0]);
    let view = store.view();
    assert!(view.is_usable());
    assert_eq!(view.revision, store.revision());
    assert_eq!(view.grid_sections, 1);
    assert_eq!(view.table, store.snapshot().table);
}
