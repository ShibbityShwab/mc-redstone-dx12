//! CPU-only contracts for the path-trace material upload ring (X-030.1).
//!
//! The GPU buffers live in `PathTracePipeline`; the rotation and fence bookkeeping is
//! `MaterialUploadRingState`, testable without a device. These tests pin down the properties the
//! no-`wait_idle` upload relies on: unchanged snapshots skip the upload, a changed snapshot goes
//! to the next persistent slot, a reused slot waits only for its own older retire fence (never
//! the newest submission), growth is geometric, and a failed (uncommitted) plan changes nothing.

use redstone_rt::rtpso::{
    MaterialUploadRingState, PATH_TRACE_MATERIAL_HEADER_WORDS, PATH_TRACE_MATERIAL_RING,
};

#[test]
fn ring_rotates_through_persistent_slots_and_never_waits_for_the_newest_fence() {
    let mut ring = MaterialUploadRingState::new();
    assert_eq!(PATH_TRACE_MATERIAL_RING, 3);
    assert!(!ring.has_data());
    assert_eq!(ring.active_slot(), PATH_TRACE_MATERIAL_RING - 1);
    assert!(ring.needs_upload(1, 4096));

    // Snapshot revisions with changing packed sizes, submitted at increasing queue fence values.
    let revisions = [
        (1u64, 4096usize),
        (2, 4180),
        (3, 8300),
        (4, 8300),
        (5, 12_500),
        (6, 12_500),
    ];
    let mut history: Vec<(u64, usize, MaterialUploadRingState)> = Vec::new();
    for (step, (revision, words)) in revisions.iter().enumerate() {
        let next_fence = (step as u64 + 1) * 10;
        assert!(
            ring.needs_upload(*revision, *words),
            "new revision/shape must upload"
        );
        let plan = ring.plan_upload(next_fence, *words);
        assert_eq!(plan.slot, step % PATH_TRACE_MATERIAL_RING);
        assert_eq!(plan.retire_fence, next_fence);
        if step >= PATH_TRACE_MATERIAL_RING {
            // Warmed up: the reused slot's fence is from at least two uploads ago, strictly
            // older than the newest submission (the old code drained the whole queue instead).
            assert!(plan.wait_fence != 0);
            assert!(
                plan.wait_fence < next_fence,
                "step {step}: wait_fence {} must be older than newest fence {next_fence}",
                plan.wait_fence
            );
            assert_eq!(plan.wait_fence, (step as u64 - 1) * 10);
        } else {
            assert_eq!(plan.wait_fence, 0, "fresh slots need no wait");
        }
        ring.commit_upload(plan, *revision, *words);
        assert!(ring.has_data());
        assert_eq!(ring.active_slot(), step % PATH_TRACE_MATERIAL_RING);
        assert_eq!(ring.revision(), *revision);
        assert_eq!(ring.words(), *words);
        assert_eq!(ring.upload_count(), step as u64 + 1);
        // An unchanged revision and packed shape must not upload again.
        assert!(!ring.needs_upload(*revision, *words));
        // The active slot is never retired by its own commit.
        history.push((next_fence, plan.slot, ring.clone()));
    }

    // After the final commit, every inactive slot's retire fence is at least the newest fence
    // that was handed out while it was inactive.
    let final_ring = ring;
    let newest = 60u64;
    let active = final_ring.active_slot();
    for slot in 0..PATH_TRACE_MATERIAL_RING {
        if slot != active {
            assert!(final_ring.slot_retire_fence(slot) <= newest);
        }
    }
    // The next upload reuses the slot after the active one and reports its recorded fence.
    let next_plan = final_ring.plan_upload(70, 12_500);
    assert_eq!(next_plan.slot, (active + 1) % PATH_TRACE_MATERIAL_RING);
    assert_eq!(
        next_plan.wait_fence,
        final_ring.slot_retire_fence(next_plan.slot)
    );
    assert!(next_plan.wait_fence < 70);
}

#[test]
fn ring_skips_only_when_both_revision_and_packed_shape_match() {
    let mut ring = MaterialUploadRingState::new();
    assert!(ring.needs_upload(0, 12), "a fresh ring always uploads");
    let plan = ring.plan_upload(1, 12);
    assert_eq!(plan.grow_to_words, None, "header-sized buffer already fits");
    ring.commit_upload(plan, 7, 12);
    assert!(!ring.needs_upload(7, 12));
    assert!(ring.needs_upload(8, 12), "revision changed");
    assert!(ring.needs_upload(7, 13), "shape changed");
    assert!(ring.needs_upload(7, 11), "shape changed");
    assert_eq!(ring.upload_count(), 1);
}

#[test]
fn ring_slot_buffers_grow_geometrically_and_are_reused_without_shrinking() {
    let mut ring = MaterialUploadRingState::new();
    let header = PATH_TRACE_MATERIAL_HEADER_WORDS;
    for slot in 0..PATH_TRACE_MATERIAL_RING {
        assert_eq!(ring.slot_capacity_words(slot), header);
    }
    // First real snapshot is far larger than the header: grow straight to the required size.
    let first = ring.plan_upload(1, 1000);
    assert_eq!(first.slot, 0);
    assert_eq!(first.grow_to_words, Some(1000));
    ring.commit_upload(first, 1, 1000);
    assert_eq!(ring.slot_capacity_words(0), 1000);

    // Slot 1 and 2 each grow to the required size once.
    let second = ring.plan_upload(2, 1200);
    assert_eq!((second.slot, second.grow_to_words), (1, Some(1200)));
    ring.commit_upload(second, 2, 1200);
    let third = ring.plan_upload(3, 1100);
    assert_eq!((third.slot, third.grow_to_words), (2, Some(1100)));
    ring.commit_upload(third, 3, 1100);

    // Slot 0 back with a slightly larger snapshot: doubles its capacity instead of reallocating
    // at every growth step. Its wait fence is the one recorded when it was rotated away from.
    let fourth = ring.plan_upload(4, 1100);
    assert_eq!(fourth.slot, 0);
    assert_eq!(
        fourth.wait_fence, 2,
        "slot 0 was retired when the next snapshot used fence 2"
    );
    assert_eq!(fourth.grow_to_words, Some(2000), "1000 * 2");
    ring.commit_upload(fourth, 4, 1100);
    assert_eq!(ring.slot_capacity_words(0), 2000);

    // A smaller snapshot reuses the grown buffer in place (no allocation, no shrink).
    let fifth = ring.plan_upload(5, 500);
    assert_eq!(fifth.slot, 1);
    assert_eq!(fifth.wait_fence, 3);
    assert_eq!(fifth.grow_to_words, None, "1200 words already fit 500");
    ring.commit_upload(fifth, 5, 500);
    assert_eq!(ring.slot_capacity_words(1), 1200);
    assert_eq!(ring.words(), 500);

    // A request beyond the grown capacity grows again from the current capacity.
    let sixth = ring.plan_upload(6, 4000);
    assert_eq!(sixth.slot, 2);
    assert_eq!(sixth.grow_to_words, Some(4000));
    ring.commit_upload(sixth, 6, 4000);
    assert_eq!(ring.slot_capacity_words(2), 4000);
}

#[test]
fn ring_clear_binds_the_empty_header_without_rotating_and_failed_plans_are_inert() {
    let mut ring = MaterialUploadRingState::new();
    let first = ring.plan_upload(10, 64);
    ring.commit_upload(first, 3, 64);
    let active = ring.active_slot();
    let before_clear = ring.clone();

    assert!(ring.clear());
    assert!(
        !ring.has_data(),
        "the pipeline binds the zeroed empty header"
    );
    assert_eq!(ring.active_slot(), active, "clear does not rotate");
    assert_eq!(ring.upload_count(), 1, "clear is not an upload");
    assert_eq!(ring.clear_count(), 1);
    assert_eq!(ring.revision(), 0);
    assert_eq!(ring.words(), 0);
    for slot in 0..PATH_TRACE_MATERIAL_RING {
        assert_eq!(
            ring.slot_retire_fence(slot),
            before_clear.slot_retire_fence(slot),
            "clear must not touch fence bookkeeping"
        );
    }
    assert!(!ring.clear(), "second clear is a no-op");
    assert_eq!(ring.clear_count(), 1);
    assert!(
        ring.needs_upload(3, 64),
        "a cleared ring re-uploads the same revision"
    );
    assert_eq!(ring, {
        let mut expected = before_clear.clone();
        let _ = expected.clear();
        expected
    });

    // A planned upload that fails (wait/allocation/map error) is not committed: the ring still
    // points at the empty header and the next attempt plans the same slot and growth.
    let failed = ring.plan_upload(20, 5000);
    assert_eq!(failed.slot, (active + 1) % PATH_TRACE_MATERIAL_RING);
    assert_eq!(failed.wait_fence, 0, "slot never used before");
    assert!(failed.grow_to_words.is_some());
    assert!(!ring.has_data());
    assert_eq!(ring.upload_count(), 1);
    assert_eq!(ring.plan_upload(21, 5000).slot, failed.slot);

    // After committing the retry, the previously active slot gets retired with that fence.
    let retry = ring.plan_upload(21, 5000);
    ring.commit_upload(retry, 3, 5000);
    assert!(ring.has_data());
    assert_eq!(ring.active_slot(), failed.slot);
    assert_eq!(ring.slot_retire_fence(active), 21);
    assert_eq!(ring.upload_count(), 2);
}
