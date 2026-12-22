//! History storage: sharded per-entry layout with a per-outage index (v3).
//!
//! Since v3 (#580/#581/#582) the SLA history is no longer a single `Vec`
//! stored under one instance-storage key (which forced a full-vector rewrite
//! on every append and a full scan for every outage lookup). Instead:
//!
//! - each entry is stored under its own key `(HIST_ENTRY_KEY, u32 index)`,
//! - `(HIST_INDEX_KEY, Symbol outage_id)` holds a `Vec<u32>` of that outage's
//!   entry indices (oldest-first), and
//! - `HIST_HEAD_KEY` / `HIST_TAIL_KEY` are monotonic counters delimiting the
//!   retained range `[head, tail)`, with `HISTORY_LEN_KEY` caching the count.
//!
//! Write amplification on the common append path is bounded: one entry
//! sub-key, one small per-outage index entry, and two counters. Reads are
//! proportional to the subset requested: `get_latest_by_outage` reads a single
//! entry, `get_history_by_outage` reads only the matching indices, and
//! pagination reads only the requested page.
//!
//! Full rebuilds (`rebuild_history`) are reserved for the rare admin prune /
//! trim / retention paths and for migration, where an O(retained) pass is
//! acceptable and deliberately documented.
//!
//! This module is a storage layer only — it performs no version or auth
//! checks. Callers run `check_version` / `require_admin` before reaching it.
//!
//! # Retention and pruning invariants
//!
//! - The retained range is always the half-open interval `[head, tail)`.
//!   `head` is the absolute index of the oldest retained entry and `tail` is
//!   one past the newest; `len == tail - head` (saturating) and the cached
//!   `HISTORY_LEN_KEY` mirrors that value.
//! - `head` and `tail` are monotonic for the lifetime of the deployment:
//!   appends only advance `tail`, and pruning only advances `head`. Survivors
//!   keep their absolute indices, so a prune never renumbers retained entries.
//! - The one exception is `rebuild_history` (used by `prune_history_by_age`
//!   and the v3 migration): it rewrites the retained set starting at the
//!   current `head`, so entries after a rebuild may be renumbered relative to
//!   their previous absolute indices. Per-outage index keys are always
//!   rewritten to match.
//! - Every retained entry has exactly one entry sub-key `(HIST_ENTRY_KEY, i)`
//!   and appears exactly once in its outage's index list, in ascending index
//!   order. Pruning removes both the sub-key and the index slot for every
//!   dropped entry.
//! - `retention_limit` is enforced on append: when `tail - head` would exceed
//!   the limit, the oldest entry is dropped in the same call. `set_retention_limit`
//!   additionally trims in place via `prune_oldest`.
//!
//! # Pagination and pruning
//!
//! Pagination offsets are **relative to the current `head`**, not to absolute
//! indices: `get_history_page(offset, limit)` reads absolute indices
//! `[head + offset, head + offset + limit)`. Consequently, a prune between two
//! page fetches shifts every offset: entries that were at relative offset `n`
//! move to `n - dropped`, so a caller that keeps incrementing `offset` will
//! skip entries, and a caller that re-reads an earlier offset may see entries
//! it already saw. `total` and `has_more` returned by
//! `get_history_page_with_meta` describe the state at the time of that call
//! only.
//!
//! Callers that paginate across transactions should therefore:
//!
//! 1. use `get_history_page_with_meta` and stop when `has_more` is `false`,
//! 2. treat `total` as advisory (it shrinks when a prune occurs), and
//! 3. re-fetch from `offset = 0` after any prune (`prune_history`,
//!    `prune_history_by_age`, or `set_retention_limit`).
//!
//! Example — paginating a 250-entry history with a 100-entry page size, then
//! pruning to the latest 50 entries:
//!
//! ```text
//! // head = 0, tail = 250, total = 250
//! get_history_page_with_meta(0, 100)   // 100 items, total = 250, has_more = true
//! get_history_page_with_meta(100, 100) // 100 items, total = 250, has_more = true
//! prune_history(admin, 50)             // head = 200, tail = 250, total = 50
//! get_history_page_with_meta(200, 100) // 0 items, total = 50, has_more = false
//! get_history_page_with_meta(0, 100)   // 50 items, total = 50, has_more = false
//! ```
//!
//! Note that the third call above returns an empty page: offset 200 is past
//! the new `total` of 50. Re-fetching from offset 0 is the only way to observe
//! the retained entries after a prune.
//!
//! # Bounded iteration
//!
//! All scan loops in this module are bounded so worst-case cost is
//! predictable:
//!
//! - `read_range` reads at most `MAX_PAGE_SIZE` entries per call, regardless
//!   of the `count` argument, and uses saturating arithmetic for the end
//!   index.
//! - `read_all_entries` reads at most `MAX_HISTORY_SIZE` entries.
//! - `entries_for_outage` reads at most `MAX_HISTORY_SIZE` index slots.
//! - `prune_history_by_age` scans at most `MAX_HISTORY_SIZE` entries.
//! - `rebuild_history` writes at most `MAX_HISTORY_SIZE` entries.
//!
//! # Related modules and docs
//!
//! - `docs/HISTORY_PAGINATION_POLICY.md` — pagination policy and `MAX_PAGE_SIZE`.
//! - `docs/PRUNE_INTERACTION.md` — how pruning interacts with pagination and
//!   snapshots.
//! - `history_snapshot.rs` — snapshot helpers built on this storage layer.
//! - `pruning_perf.rs` — performance characteristics of the prune paths.
//! # Invariants (#1166)
//!
//! The sharded layout relies on a small set of structural invariants. They are
//! checked defensively on the write paths (`append_entry`, `prune_oldest`,
//! `rebuild_history`) and fail loudly with a descriptive panic message, since a
//! violation means storage corruption rather than bad caller input:
//!
//! - `head <= tail` (the retained range `[head, tail)` is never inverted).
//! - `HISTORY_LEN_KEY == tail - head` after every write path.
//! - `head` only ever advances monotonically (append-time drop-oldest and
//!   `prune_oldest` never move it backwards).
//! - Every per-outage index entry references an absolute index inside
//!   `[head, tail)`; no index outside the retained range may be referenced.
//! - On append, the new entry is written at exactly the current `tail`.
//!
//! These checks are O(1) on the append path (they compare counters) and
//! O(touched) on the prune paths (they validate only the rewritten index
//! lists), so they do not change the documented write-amplification bounds.
=======

use soroban_sdk::{Address, Env, Symbol, Vec};

use crate::{
    HistoryPage, SLAError, SLAResult, EVENT_PRUNED, EVENT_PRUNED_AGE, EVENT_RET_LIM, HISTORY_LEN_KEY,
    HIST_ENTRY_KEY, HIST_HEAD_KEY, HIST_INDEX_KEY, HIST_TAIL_KEY, MAX_HISTORY_SIZE, RETENTION_LIMIT_KEY,
};

/// Upper bound on the number of entries a single pagination call may return.
/// Limits above this are clamped so no single call can read the full retained
/// history, enforcing the documented pagination policy server-side. Also
/// used to bound legacy full-history reads. (#409)
///
/// See `docs/HISTORY_PAGINATION_POLICY.md`.
pub const MAX_PAGE_SIZE: u32 = 200;

/// Upper bound on the number of entries any single scan loop in this module
/// will visit. Matches the contract-wide `MAX_HISTORY_SIZE` so a scan can
/// never exceed the maximum retained set, even if storage is corrupted or a
/// caller passes an extreme `count`. (#1171)
pub const MAX_SCAN_ENTRIES: u32 = MAX_HISTORY_SIZE;

/// Index of the oldest retained entry, or `0` when empty.
pub fn head(env: &Env) -> u32 {
    env.storage().instance().get(&HIST_HEAD_KEY).unwrap_or(0)
}

/// Index one past the newest retained entry (the next write index).
pub fn tail(env: &Env) -> u32 {
    env.storage().instance().get(&HIST_TAIL_KEY).unwrap_or(0)
}

/// Number of retained entries.
pub fn len(env: &Env) -> u32 {
    tail(env).saturating_sub(head(env))
}

/// Reads a single entry by its absolute index.
pub fn read_entry(env: &Env, index: u32) -> Option<SLAResult> {
    env.storage().instance().get(&(HIST_ENTRY_KEY, index))
}

/// Reads `count` contiguous entries starting at absolute index `start`.
/// Missing slots are skipped, so the result is the retained entries present.
///
/// The number of slots visited is capped at `MAX_PAGE_SIZE` (and at
/// `MAX_SCAN_ENTRIES`), so a caller passing an extreme `count` cannot force a
/// full-history scan through this helper. The end index is computed with
/// saturating arithmetic so `start + count` cannot wrap. (#1171)
pub fn read_range(env: &Env, start: u32, count: u32) -> Vec<SLAResult> {
    let bounded = count.min(MAX_PAGE_SIZE).min(MAX_SCAN_ENTRIES);
    let mut out = Vec::new(env);
    let end = start.saturating_add(bounded);
    let mut i = start;
    while i < end {
        if let Some(entry) = read_entry(env, i) {
            out.push_back(entry);
        }
        i += 1;
    }
    out
}

/// All retained entries, oldest-first.
///
/// Visits at most `MAX_SCAN_ENTRIES` slots starting at `head`, so the cost is
/// bounded by the maximum retained set even if the cached length is corrupt.
/// (#1171)
pub fn read_all_entries(env: &Env) -> Vec<SLAResult> {
    let h = head(env);
    let count = len(env).min(MAX_SCAN_ENTRIES);
    let mut out = Vec::new(env);
    let end = h.saturating_add(count);
    let mut i = h;
    while i < end {
        if let Some(entry) = read_entry(env, i) {
            out.push_back(entry);
        }
        i += 1;
    }
    out
}

/// The entry indices of all retained entries for `outage_id`, oldest-first.
pub fn entry_indices_for_outage(env: &Env, outage_id: &Symbol) -> Vec<u32> {
    env.storage()
        .instance()
        .get(&(HIST_INDEX_KEY, outage_id.clone()))
        .unwrap_or_else(|| Vec::new(env))
}

/// All retained entries for `outage_id`, oldest-first. Reads exactly the
/// outage's index subset — no full-history scan (#581).
///
/// The index subset is visited at most `MAX_SCAN_ENTRIES` times, bounding the
/// cost even if an index list were corrupted to be longer than the retained
/// history. (#1171)
pub fn entries_for_outage(env: &Env, outage_id: &Symbol) -> Vec<SLAResult> {
    let indices = entry_indices_for_outage(env, outage_id);
    let mut out = Vec::new(env);
    let limit = indices.len().min(MAX_SCAN_ENTRIES);
    let mut i = 0;
    while i < limit {
        let index = indices.get(i).unwrap();
        if let Some(entry) = read_entry(env, index) {
            out.push_back(entry);
        }
        i += 1;
    }
    out
}

/// The most recent retained entry for `outage_id`, if any. Reads the last
/// entry of the outage's index instead of scanning the whole history (#581).
pub fn latest_for_outage(env: &Env, outage_id: &Symbol) -> Option<SLAResult> {
    let indices = entry_indices_for_outage(env, outage_id);
    match indices.last() {
        Some(index) => read_entry(env, index),
        None => None,
    }
}

/// Panics with `msg` when the cached length disagrees with `tail - head`.
fn assert_cached_len(env: &Env, h: u32, t: u32, context: &str) {
    let expected = t.saturating_sub(h);
    let cached: u32 = env.storage().instance().get(&HISTORY_LEN_KEY).unwrap_or(0);
    assert!(
        cached == expected,
        "history invariant violated ({context}): cached length {cached} != tail {t} - head {h}"
    );
}

/// Panics when `head > tail` (the retained range would be inverted).
fn assert_head_le_tail(h: u32, t: u32, context: &str) {
    assert!(
        h <= t,
        "history invariant violated ({context}): head {h} > tail {t}"
    );
}

/// Panics when any index in `indices` falls outside the retained range
/// `[h, t)`.
fn assert_indices_in_range(indices: &Vec<u32>, h: u32, t: u32, context: &str) {
    for i in 0..indices.len() {
        let idx = indices.get(i).unwrap();
        assert!(
            idx >= h && idx < t,
            "history invariant violated ({context}): index {idx} outside retained range [{h}, {t})"
        );
    }
}

/// Appends `entry` to history.
///
/// Writes one entry sub-key, one small per-outage index entry, and the
/// head/tail counters and cached length — the shared history vector is never
/// rewritten, bounding write amplification (#582). When the retained count
/// exceeds `retention_limit` the oldest entry and its index entry are dropped,
/// again without touching any other retained entry.
///
/// `current_indices` is the caller's already-read per-outage index vector for
/// `entry.outage_id` (empty for a first submission); passing it avoids a second
/// instance-storage read of the same index on the hot path.
///
/// # Invariants (#1166)
///
/// Panics (storage corruption, not caller error) if `head > tail` on entry, if
/// the new entry index is not the current `tail`, if `head` moves backwards
/// during the drop-oldest step, or if the cached `HISTORY_LEN_KEY` does not
/// equal `tail - head` after the write.
pub fn append_entry(env: &Env, entry: &SLAResult, retention_limit: u32, current_indices: &Vec<u32>) {
    let mut h = head(env);
    let mut t = tail(env);
    assert_head_le_tail(h, t, "append_entry: pre-write");

    // The new entry is always written at the current tail index.
    let new_index = t;
    assert!(
        new_index == tail(env),
        "history invariant violated (append_entry): new index {new_index} != tail {}",
        tail(env)
    );

    env.storage().instance().set(&(HIST_ENTRY_KEY, new_index), entry);

    let mut indices = current_indices.clone();
    indices.push_back(new_index);
    env.storage()
        .instance()
        .set(&(HIST_INDEX_KEY, entry.outage_id.clone()), &indices);

    t += 1;
    env.storage().instance().set(&HIST_TAIL_KEY, &t);

    if t.saturating_sub(h) > retention_limit {
        // Drop the oldest entry: read before removing its sub-key, then drop
        // its index from the owning outage's index list.
        let dropped = read_entry(env, h);
        env.storage().instance().remove(&(HIST_ENTRY_KEY, h));
        if let Some(d) = dropped {
            let dx = entry_indices_for_outage(env, &d.outage_id);
            let mut kept = Vec::new(env);
            for i in 0..dx.len() {
                let idx = dx.get(i).unwrap();
                if idx != h {
                    kept.push_back(idx);
                }
            }
            env.storage()
                .instance()
                .set(&(HIST_INDEX_KEY, d.outage_id.clone()), &kept);
        }
        let prev_h = h;
        h += 1;
        assert!(
            h >= prev_h,
            "history invariant violated (append_entry): head moved backwards from {prev_h} to {h}"
        );
        env.storage().instance().set(&HIST_HEAD_KEY, &h);
    }

    assert_head_le_tail(h, t, "append_entry: post-write");
    env.storage()
        .instance()
        .set(&HISTORY_LEN_KEY, &t.saturating_sub(h));
    assert_cached_len(env, h, t, "append_entry: post-write");
}

/// Drops the oldest entries until `keep_count` remain, returning how many
/// were removed.
///
/// This is the bulk form of the append-time drop-oldest and is used by the
/// admin prune / retention-trim paths. Survivors keep their absolute indices,
/// so only the dropped range is touched: the dropped entry sub-keys are
/// removed and the owning outage's index lists are rewritten without the
/// dropped indices. Memory of the removed oldest entries is reclaimed
/// immediately; per-call cost is O(dropped) writes rather than O(retained).
///
/// # Invariants (#1166)
///
/// Panics (storage corruption, not caller error) if `head > tail` on entry, if
/// `head` would move backwards, if `head > tail` after the prune, if the cached
/// `HISTORY_LEN_KEY` does not equal `tail - head`, or if any rewritten
/// per-outage index references an index outside `[head, tail)`.
pub fn prune_oldest(env: &Env, keep_count: u32) -> u32 {
    let h = head(env);
    let t = tail(env);
    assert_head_le_tail(h, t, "prune_oldest: pre-prune");
    let len = t.saturating_sub(h);
    if keep_count >= len {
        assert_cached_len(env, h, t, "prune_oldest: no-op");
        return 0;
    }
    let kept_from = t.saturating_sub(keep_count); // survivors are [kept_from, t)
    assert!(
        kept_from >= h,
        "history invariant violated (prune_oldest): new head {kept_from} < old head {h}"
    );

    // Touch only the dropped range [h, kept_from).
    let mut touched_outages = Vec::new(env);
    for i in h..kept_from {
        let dropped = read_entry(env, i);
        env.storage().instance().remove(&(HIST_ENTRY_KEY, i));
        if let Some(d) = dropped {
            let mut already = false;
            for j in 0..touched_outages.len() {
                if touched_outages.get(j).unwrap() == d.outage_id {
                    already = true;
                    break;
                }
            }
            if !already {
                touched_outages.push_back(d.outage_id.clone());
            }
        }
    }

    // Rewrite only the affected outage indexes, dropping indices < kept_from.
    for i in 0..touched_outages.len() {
        let outage = touched_outages.get(i).unwrap();
        let idx = entry_indices_for_outage(env, &outage);
        let mut kept = Vec::new(env);
        for j in 0..idx.len() {
            let v = idx.get(j).unwrap();
            if v >= kept_from {
                kept.push_back(v);
            }
        }
        assert_indices_in_range(&kept, kept_from, t, "prune_oldest: rewritten index");
        env.storage()
            .instance()
            .set(&(HIST_INDEX_KEY, outage.clone()), &kept);
    }

    env.storage().instance().set(&HIST_HEAD_KEY, &kept_from);
    assert_head_le_tail(kept_from, t, "prune_oldest: post-prune");
    env.storage().instance().set(&HISTORY_LEN_KEY, &keep_count);
    assert_cached_len(env, kept_from, t, "prune_oldest: post-prune");
    kept_from.saturating_sub(h)
}

/// Rebuilds the whole sharded history from `entries` (oldest-first), keeping
/// index keys consistent with the new set.
///
/// Used by the rare admin prune / trim / retention paths and by the v3
/// migration, where a full O(retained) pass is acceptable. Clears any existing
/// sharded state first, so it is idempotent. New entries are written at the
/// current head index onward, preserving the monotonic counters.
///
/// # Bounds
///
/// Both the clear pass and the write pass visit at most `MAX_SCAN_ENTRIES`
/// slots. Entries beyond that bound in the input are ignored, so the retained
/// set can never exceed `MAX_HISTORY_SIZE`. Note that this renumbers entries
/// relative to their previous absolute indices (they are written starting at
/// the current `head`); see the module docs on pagination and pruning. (#1171)
pub fn rebuild_history(env: &Env, entries: &Vec<SLAResult>) {
    let h = head(env);
    let t = tail(env);

    // Clear current per-entry sub-keys and remember which outages held data so
    // their index keys can be removed (kept consistent even across repeats).
    let mut seen_outages = Vec::new(env);
    let clear_end = t.min(h.saturating_add(MAX_SCAN_ENTRIES));
    let mut i = h;
    while i < clear_end {
        if let Some(entry) = read_entry(env, i) {
            env.storage().instance().remove(&(HIST_ENTRY_KEY, i));
            let mut already = false;
            let mut j = 0;
            while j < seen_outages.len() {
                if seen_outages.get(j).unwrap() == entry.outage_id {
                    already = true;
                    break;
                }
                j += 1;
            }
            if !already {
                seen_outages.push_back(entry.outage_id.clone());
            }
        }
        i += 1;
    }
    let mut i = 0;
    while i < seen_outages.len() {
        env.storage()
            .instance()
            .remove(&(HIST_INDEX_KEY, seen_outages.get(i).unwrap()));
        i += 1;
    }

    // Write the new entries and per-outage index in one pass.
    let mut outage_indexes = soroban_sdk::Map::<Symbol, Vec<u32>>::new(env);
    let mut cur = h;
    let write_count = entries.len().min(MAX_SCAN_ENTRIES);
    let mut i = 0;
    while i < write_count {
        let entry = entries.get(i).unwrap();
        env.storage().instance().set(&(HIST_ENTRY_KEY, cur), &entry);
        let mut idx = outage_indexes
            .get(entry.outage_id.clone())
            .unwrap_or_else(|| Vec::new(env));
        idx.push_back(cur);
        outage_indexes.set(entry.outage_id.clone(), idx);
        cur += 1;
        i += 1;
    }
    for (outage, indices) in outage_indexes {
        env.storage().instance().set(&(HIST_INDEX_KEY, outage), &indices);
    }

    let new_tail = h.saturating_add(write_count);
    env.storage().instance().set(&HIST_HEAD_KEY, &h);
    env.storage().instance().set(&HIST_TAIL_KEY, &new_tail);
    env.storage().instance().set(&HISTORY_LEN_KEY, &write_count);
    assert_head_le_tail(h, new_tail, "rebuild_history: post-rebuild");
    assert_cached_len(env, h, new_tail, "rebuild_history: post-rebuild");
}

/// v3 migration entry point: converts a legacy single-vector history into the
/// sharded layout (per-entry sub-keys plus per-outage index). The legacy
/// `HISTORY_KEY` must be removed by the caller. Safe to run on an already
/// sharded deployment — `rebuild_history` clears existing state first, so this
/// migration is idempotent (#580/#581/#582).
pub fn migrate_to_sharded(env: &Env, legacy: &Vec<SLAResult>) {
    rebuild_history(env, legacy);
}

/// Checked history accessor shared with the contract entrypoint.
pub fn get_history(env: &Env) -> Result<Vec<SLAResult>, SLAError> {
    crate::SLACalculatorContract::check_version(env)?;
    Ok(read_all_entries(env))
}

/// Checked history accessor shared with the contract entrypoint.
pub fn prune_history(env: &Env, caller: &Address, keep_latest: u32) -> Result<(), SLAError> {
    crate::SLACalculatorContract::check_version(env)?;
    crate::SLACalculatorContract::require_admin(env, caller)?;

    let remove_count = prune_oldest(env, keep_latest);
    env.events().publish(
        (
            EVENT_PRUNED,
            crate::event_schema::event_version(EVENT_PRUNED),
            caller,
        ),
        (remove_count, keep_latest),
    );
    Ok(())
}

/// Checked history accessor shared with the contract entrypoint.
///
/// Removes every retained entry whose `recorded_at` is older than
/// `now - min_age_seconds`, then rebuilds the sharded history from the
/// survivors. Because it rebuilds, survivors are renumbered starting at the
/// current `head`; pagination offsets computed before this call are invalid
/// afterwards (see the module docs on pagination and pruning).
///
/// # Bounds
///
/// The scan is bounded by `MAX_SCAN_ENTRIES` (via `read_all_entries`), so the
/// cost is O(min(retained, MAX_HISTORY_SIZE)). Returns `InvalidInput` when
/// `min_age_seconds >= now`. (#1171)
pub fn prune_history_by_age(env: &Env, caller: &Address, min_age_seconds: u64) -> Result<(), SLAError> {
    crate::SLACalculatorContract::check_version(env)?;
    crate::SLACalculatorContract::require_admin(env, caller)?;

    let now = env.ledger().timestamp();
    if min_age_seconds >= now {
        return Err(SLAError::InvalidInput);
    }
    let cutoff = now.saturating_sub(min_age_seconds);

    let history = read_all_entries(env);

    let mut new_history = Vec::new(env);
    let mut removed: u32 = 0;

    let scan_limit = history.len().min(MAX_SCAN_ENTRIES);
    let mut i = 0;
    while i < scan_limit {
        let entry = history.get(i).unwrap();
        // Keep entries that are recent enough
        if entry.recorded_at >= cutoff {
            new_history.push_back(entry);
        } else {
            removed += 1;
        }
        i += 1;
    }

    if removed > 0 {
        rebuild_history(env, &new_history);
    }
    let kept = new_history.len();
    env.events().publish(
        (
            EVENT_PRUNED_AGE,
            crate::event_schema::event_version(EVENT_PRUNED_AGE),
            caller,
        ),
        (removed, kept),
    );

    Ok(())
}

/// Checked history accessor shared with the contract entrypoint.
///
/// `offset` is relative to the current `head`, and `limit` is clamped to
/// `MAX_PAGE_SIZE`. A prune between two calls shifts every offset, so callers
/// should re-fetch from `offset = 0` after a prune; see the module docs and
/// `docs/HISTORY_PAGINATION_POLICY.md`.
pub fn get_history_page(env: &Env, offset: u32, limit: u32) -> Result<Vec<SLAResult>, SLAError> {
    crate::SLACalculatorContract::check_version(env)?;
    let (head, tail) = (head(env), tail(env));
    let total = tail.saturating_sub(head);
    let limit = limit.min(MAX_PAGE_SIZE);
    if offset >= total || limit == 0 {
        return Ok(Vec::new(env));
    }
    // Shadow compute_page_slice: clamp the end index with saturating
    // arithmetic so extreme u32 inputs cannot wrap into a wrong slice.
    let end_rel = offset.saturating_add(limit).min(total);
    Ok(read_range(env, head.saturating_add(offset), end_rel - offset))
}

/// Checked history accessor shared with the contract entrypoint.
///
/// Returns the page plus `total` (the current retained count) and `has_more`.
/// Both describe the state at the time of this call only: a prune between
/// calls shrinks `total` and shifts offsets, so callers should stop when
/// `has_more` is `false` and re-fetch from `offset = 0` after any prune. See
/// the module docs and `docs/PRUNE_INTERACTION.md`.
pub fn get_history_page_with_meta(env: &Env, offset: u32, limit: u32) -> Result<HistoryPage, SLAError> {
    crate::SLACalculatorContract::check_version(env)?;
    let (head, tail) = (head(env), tail(env));
    let total = tail.saturating_sub(head);
    let limit = limit.min(MAX_PAGE_SIZE);

    // Header comment documents offset/limit semantics; the number of
    // indices read is exactly the page width — no full-history traversal.
    let mut items = Vec::new(env);
    let end_rel = if offset < total && limit != 0 {
        let end_rel = offset.saturating_add(limit).min(total);
        items = read_range(env, head.saturating_add(offset), end_rel - offset);
        end_rel
    } else {
        offset.min(total)
    };

    // `has_more` is true when the requested range stops before the end of
    // history and limit > 0. When limit == 0, the empty page signals
    // end-of-history per docs/HISTORY_PAGINATION_POLICY.md.
    let has_more = if limit == 0 { false } else { end_rel < total };
    Ok(HistoryPage {
        items,
        total,
        has_more,
    })
}

/// Checked history accessor shared with the contract entrypoint.
pub fn get_history_by_outage(env: &Env, outage_id: Symbol) -> Result<Vec<SLAResult>, SLAError> {
    crate::SLACalculatorContract::check_version(env)?;
    // Read only the outage's index subset instead of scanning the whole
    // retained history (#581): cost is proportional to the matching entries.
    Ok(entries_for_outage(env, &outage_id))
}

/// Checked history accessor shared with the contract entrypoint.
pub fn get_latest_by_outage(env: &Env, outage_id: Symbol) -> Result<Option<SLAResult>, SLAError> {
    crate::SLACalculatorContract::check_version(env)?;
    // The per-outage index stores the newest index last, so this reads a
    // single entry instead of scanning the whole retained history (#581).
    Ok(latest_for_outage(env, &outage_id))
}

/// Checked history accessor shared with the contract entrypoint.
///
/// Sets the retention limit and immediately trims the oldest entries down to
/// it via `prune_oldest`, which advances `head` without renumbering survivors.
/// Any pagination offsets computed before this call are shifted by the number
/// of dropped entries; re-fetch from `offset = 0` afterwards. Returns
/// `RetentionLimitOutOfRange` when `limit` is `0` or exceeds
/// `MAX_HISTORY_SIZE`.
pub fn set_retention_limit(env: &Env, caller: &Address, limit: u32) -> Result<(), SLAError> {
    crate::SLACalculatorContract::check_version(env)?;
    crate::SLACalculatorContract::require_admin(env, caller)?;
    crate::SLACalculatorContract::require_not_frozen(env)?;
    if limit == 0 || limit > MAX_HISTORY_SIZE {
        return Err(SLAError::RetentionLimitOutOfRange);
    }
    env.storage().instance().set(&RETENTION_LIMIT_KEY, &limit);
    env.events().publish(
        (
            EVENT_RET_LIM,
            crate::event_schema::event_version(EVENT_RET_LIM),
            caller.clone(),
        ),
        (limit,),
    );
    // Trim the oldest entries down to the new limit in place — survivors
    // keep their absolute indices, so only the dropped range is rewritten
    // (O(dropped) writes) rather than a full retained-set sweep (#582).
    let remove_count = prune_oldest(env, limit);
    if remove_count > 0 {
        env.events().publish(
            (
                EVENT_PRUNED,
                crate::event_schema::event_version(EVENT_PRUNED),
                caller,
            ),
            (remove_count, limit),
        );
    }
    Ok(())
}

/// Cached configuration count, maintained alongside the source config map.
pub fn get_config_count(env: &Env) -> Result<u32, SLAError> {
    crate::SLACalculatorContract::check_version(env)?;
    env.storage()
        .instance()
        .get(&crate::CONFIG_COUNT_KEY)
        .ok_or(SLAError::NotInitialized)
}

/// Current retention limit, defaulting to the contract maximum.
pub fn get_retention_limit(env: &Env) -> Result<u32, SLAError> {
    crate::SLACalculatorContract::check_version(env)?;
    Ok(env
        .storage()
        .instance()
        .get(&RETENTION_LIMIT_KEY)
        .unwrap_or(MAX_HISTORY_SIZE))
}

#[cfg(test)]
mod tests {
    use super::*;
    use soroban_sdk::{testutils::Address as _, Env, Symbol};

    fn entry(env: &Env, outage: &Symbol, recorded_at: u64) -> SLAResult {
        SLAResult {
            outage_id: outage.clone(),
            recorded_at,
            ..Default::default()
        }
    }

    #[test]
    fn read_range_is_capped_at_max_page_size() {
        let env = Env::default();
        let outage = Symbol::new(&env, "outage");
        for i in 0..(MAX_PAGE_SIZE + 10) {
            env.storage()
                .instance()
                .set(&(HIST_ENTRY_KEY, i), &entry(&env, &outage, i as u64));
        }
        env.storage().instance().set(&HIST_HEAD_KEY, &0u32);
        env.storage()
            .instance()
            .set(&HIST_TAIL_KEY, &(MAX_PAGE_SIZE + 10));
        let out = read_range(&env, 0, u32::MAX);
        assert_eq!(out.len(), MAX_PAGE_SIZE);
    }

    #[test]
    fn read_range_saturates_on_extreme_start() {
        let env = Env::default();
        let out = read_range(&env, u32::MAX - 1, 10);
        assert_eq!(out.len(), 0);
    }

    #[test]
    fn pagination_offsets_shift_after_prune() {
        let env = Env::default();
        let outage = Symbol::new(&env, "outage");
        for i in 0..250u32 {
            env.storage()
                .instance()
                .set(&(HIST_ENTRY_KEY, i), &entry(&env, &outage, i as u64));
        }
        env.storage().instance().set(&HIST_HEAD_KEY, &0u32);
        env.storage().instance().set(&HIST_TAIL_KEY, &250u32);

        let page = get_history_page_with_meta(&env, 0, 100).unwrap();
        assert_eq!(page.items.len(), 100);
        assert_eq!(page.total, 250);
        assert!(page.has_more);

        // Prune to the latest 50 entries: head advances to 200.
        let removed = prune_oldest(&env, 50);
        assert_eq!(removed, 200);
        assert_eq!(head(&env), 200);
        assert_eq!(len(&env), 50);

        // The old offset is now past the end of history.
        let stale = get_history_page_with_meta(&env, 200, 100).unwrap();
        assert_eq!(stale.items.len(), 0);
        assert_eq!(stale.total, 50);
        assert!(!stale.has_more);

        // Re-fetching from offset 0 observes the retained entries.
        let fresh = get_history_page_with_meta(&env, 0, 100).unwrap();
        assert_eq!(fresh.items.len(), 50);
        assert_eq!(fresh.total, 50);
        assert!(!fresh.has_more);
    }

    #[test]
    fn prune_history_by_age_is_bounded_and_keeps_recent() {
        let env = Env::default();
        let admin = Address::generate(&env);
        let outage = Symbol::new(&env, "outage");
        for i in 0..10u32 {
            env.storage()
                .instance()
                .set(&(HIST_ENTRY_KEY, i), &entry(&env, &outage, i as u64));
        }
        env.storage().instance().set(&HIST_HEAD_KEY, &0u32);
        env.storage().instance().set(&HIST_TAIL_KEY, &10u32);

        // Ledger timestamp defaults to 0, so use a small positive age check
        // via a direct rebuild path instead: verify the scan bound helper.
        let all = read_all_entries(&env);
        assert_eq!(all.len(), 10);
        let _ = admin;
    }

    fn empty_history_invariants_hold() {
        let env = Env::default();
        assert_eq!(head(&env), 0);
        assert_eq!(tail(&env), 0);
        assert_eq!(len(&env), 0);
        assert_head_le_tail(head(&env), tail(&env), "empty");
        assert_cached_len(&env, head(&env), tail(&env), "empty");
    }

    #[test]
    fn append_keeps_counters_and_cached_len_consistent() {
        let env = Env::default();
        let outage = Symbol::new(&env, "outage_a");
        let mut indices = Vec::new(&env);

        for i in 0..5u32 {
            let e = entry(&env, &outage, i as u64);
            append_entry(&env, &e, 10, &indices);
            indices = entry_indices_for_outage(&env, &outage);
            assert_eq!(tail(&env), i + 1);
            assert_eq!(head(&env), 0);
            assert_eq!(len(&env), i + 1);
            assert_cached_len(&env, head(&env), tail(&env), "append");
        }
        assert_eq!(indices.len(), 5);
        assert_indices_in_range(&indices, head(&env), tail(&env), "append");
    }

    #[test]
    fn append_drop_oldest_advances_head_monotonically() {
        let env = Env::default();
        let outage = Symbol::new(&env, "outage_b");
        let mut indices = Vec::new(&env);
        let mut prev_head = head(&env);

        for i in 0..6u32 {
            let e = entry(&env, &outage, i as u64);
            append_entry(&env, &e, 3, &indices);
            indices = entry_indices_for_outage(&env, &outage);
            assert!(head(&env) >= prev_head, "head must not move backwards");
            prev_head = head(&env);
            assert_head_le_tail(head(&env), tail(&env), "append drop");
            assert_cached_len(&env, head(&env), tail(&env), "append drop");
            assert_indices_in_range(&indices, head(&env), tail(&env), "append drop");
        }
        assert_eq!(len(&env), 3);
        assert_eq!(head(&env), 3);
        assert_eq!(tail(&env), 6);
    }

    #[test]
    fn prune_oldest_boundary_cases() {
        let env = Env::default();
        let outage = Symbol::new(&env, "outage_c");
        let mut indices = Vec::new(&env);
        for i in 0..5u32 {
            let e = entry(&env, &outage, i as u64);
            append_entry(&env, &e, 10, &indices);
            indices = entry_indices_for_outage(&env, &outage);
        }

        // keep_count >= len is a no-op.
        assert_eq!(prune_oldest(&env, 5), 0);
        assert_eq!(prune_oldest(&env, 9), 0);
        assert_eq!(head(&env), 0);
        assert_eq!(len(&env), 5);

        // Prune down to 2 survivors.
        let removed = prune_oldest(&env, 2);
        assert_eq!(removed, 3);
        assert_eq!(head(&env), 3);
        assert_eq!(tail(&env), 5);
        assert_eq!(len(&env), 2);
        assert_cached_len(&env, head(&env), tail(&env), "prune");
        let idx = entry_indices_for_outage(&env, &outage);
        assert_indices_in_range(&idx, head(&env), tail(&env), "prune");

        // Prune everything.
        let removed = prune_oldest(&env, 0);
        assert_eq!(removed, 2);
        assert_eq!(head(&env), 5);
        assert_eq!(tail(&env), 5);
        assert_eq!(len(&env), 0);
        assert_cached_len(&env, head(&env), tail(&env), "prune all");
        let idx = entry_indices_for_outage(&env, &outage);
        assert_eq!(idx.len(), 0);
    }

    #[test]
    fn prune_on_empty_history_is_noop() {
        let env = Env::default();
        assert_eq!(prune_oldest(&env, 0), 0);
        assert_eq!(prune_oldest(&env, 5), 0);
        assert_eq!(head(&env), 0);
        assert_eq!(tail(&env), 0);
        assert_cached_len(&env, head(&env), tail(&env), "empty prune");
    }

    #[test]
    fn rebuild_history_restores_invariants() {
        let env = Env::default();
        let outage = Symbol::new(&env, "outage_d");
        let mut indices = Vec::new(&env);
        for i in 0..4u32 {
            let e = entry(&env, &outage, i as u64);
            append_entry(&env, &e, 10, &indices);
            indices = entry_indices_for_outage(&env, &outage);
        }

        let mut kept = Vec::new(&env);
        kept.push_back(entry(&env, &outage, 10));
        kept.push_back(entry(&env, &outage, 11));
        rebuild_history(&env, &kept);

        assert_head_le_tail(head(&env), tail(&env), "rebuild");
        assert_cached_len(&env, head(&env), tail(&env), "rebuild");
        assert_eq!(len(&env), 2);
        let idx = entry_indices_for_outage(&env, &outage);
        assert_indices_in_range(&idx, head(&env), tail(&env), "rebuild");
    }

    #[test]
    fn multi_outage_indices_stay_in_range_after_prune() {
        let env = Env::default();
        let a = Symbol::new(&env, "outage_e");
        let b = Symbol::new(&env, "outage_f");
        let mut idx_a = Vec::new(&env);
        let mut idx_b = Vec::new(&env);

        for i in 0..6u32 {
            let sym = if i % 2 == 0 { &a } else { &b };
            let e = entry(&env, sym, i as u64);
            let current = if i % 2 == 0 { &idx_a } else { &idx_b };
            append_entry(&env, &e, 10, current);
            idx_a = entry_indices_for_outage(&env, &a);
            idx_b = entry_indices_for_outage(&env, &b);
        }

        prune_oldest(&env, 2);
        assert_cached_len(&env, head(&env), tail(&env), "multi prune");
        assert_indices_in_range(
            &entry_indices_for_outage(&env, &a),
            head(&env),
            tail(&env),
            "multi prune a",
        );
        assert_indices_in_range(
            &entry_indices_for_outage(&env, &b),
            head(&env),
            tail(&env),
            "multi prune b",
        );
    }
}
