# History Pagination Policy

> **Status:** Active
> **Reference:** [Issue #263](https://github.com/ApexChainx/ApexChainx-Contracts/issues/263)
> **Last updated:** 2026-12-18
> **Audience:** Backend consumers, operators, and contract contributors

## Table of Contents

- [Overview](#overview)
- [Contract implementation](#contract-implementation)
- [Policy: offset semantics](#policy-offset-semantics)
- [Policy: limit & page size](#policy-limit--page-size)
- [Policy: end-of-history signalling](#policy-end-of-history-signalling)
- [Policy: pagination metadata](#policy-pagination-metadata)
- [Policy: overflow safety](#policy-overflow-safety)
- [Policy: ordering & stability](#policy-ordering--stability)
- [Consumer example](#consumer-example)
- [Canonical source of truth](#canonical-source-of-truth)

## Overview

The contract exposes SLA calculation history through read-only accessors.
Since storage version 3, history entries are stored individually under
`HISTE` indices, with `HISTH`/`HISTT` delimiting the retained range and
`HISTLEN` caching its length. The old `HIST` vector is migration-only. This
policy defines how paginated reads behave and what consumers may rely on.

The canonical behaviour is the contract's actual return behaviour; this
document exists to make that behaviour explicit and reviewable.

## Contract implementation

The paginated accessors are:

```rust
pub fn get_history_page(env: Env, offset: u32, limit: u32) -> Result<Vec<SLAResult>, SLAError>
pub fn get_history_page_with_meta(env: Env, offset: u32, limit: u32) -> Result<HistoryPage, SLAError>
```

Each is implemented in two places that must stay in lockstep:

- `apexchainx_calculator/src/lib.rs` — the `#[contractimpl]` entry point
  (the on-chain method consumers call).
- `apexchainx_calculator/src/history.rs` — the module-level helper.

Both clamp `limit` to `MAX_PAGE_SIZE`, compute the end using saturating
arithmetic, and read only the requested range of entry keys. History is capped
at `MAX_HISTORY_SIZE` (1000) retained entries. New entries append at the tail;
retention and admin pruning may remove entries from the head.

Related references: the [history storage module](../apexchainx_calculator/src/history.rs),
[pruning interaction policy](PRUNE_INTERACTION.md), and
[TypeScript parity contract](TS_PARITY_CONTRACT.md).

## Policy: offset semantics

- `offset` is the **0-based index** of the first entry within the currently
  retained history.
- Entries are stored **oldest-first** (insertion order). `offset = 0` is the
  oldest currently retained result; the largest valid offset is `total - 1`.
- An `offset >= total` (including any offset on an empty history) returns an
  **empty page** — it is **not** an error.
- Offsets are `u32`. Extreme offsets such as `u32::MAX` are therefore
  representable and simply produce an empty page.

## Policy: limit & page size

- `limit` is the **maximum number of entries** returned per page.
- `limit` **is clamped** to `MAX_PAGE_SIZE` (**200**, defined in
  `apexchainx_calculator/src/history.rs`). A call therefore returns at most 200
  entries even if more were requested.
- For a positive limit, the page width is
  `min(min(limit, MAX_PAGE_SIZE), total - offset)` when `offset < total`;
  otherwise it is zero.
- Prefer a positive `limit` no greater than 200. With the legacy
  `get_history_page` accessor, a short page signals the end of current history
  only if the requested limit is at most 200. A request above 200 is clamped,
  so use `has_more` from `get_history_page_with_meta` or request at most 200.
- `limit == 0` returns an empty page (zero items requested).
- `limit` is `u32`, so consumers may pass up to `u32::MAX` safely (see
  [overflow safety](#policy-overflow-safety)); it is simply clamped.

## Policy: end-of-history signalling

For a **positive** limit, consumers can use either of these end-of-current-
history signals:

1. `has_more == false` on `get_history_page_with_meta`.
2. A returned page shorter than the requested limit, when the requested limit
   is at most `MAX_PAGE_SIZE`.

An empty page also occurs when `offset >= total`. Do not use `limit == 0` to
probe for end-of-history: it returns an empty page and `has_more == false`
even when entries remain.

## Policy: pagination metadata

`get_history_page_with_meta` returns the same page as `get_history_page`
wrapped in a `HistoryPage` struct:

```rust
pub struct HistoryPage {
    pub items: Vec<SLAResult>, // identical to get_history_page(offset, limit)
    pub total: u32,            // full history length at read time
    pub has_more: bool,        // positive effective limit and returned range ends before total
}
```

- `items` is **byte-for-byte identical** to `get_history_page(offset, limit)`
  for the same inputs; the legacy accessor remains unchanged for backward
  compatibility.
- `total` is the number of retained entries at the time of this read.
- After clamping the limit, `has_more` is true exactly when the effective
  limit is positive and the end of the returned range is before `total`.
  Therefore, `has_more` reflects the clamped range: a request for 500 returns
  at most 200 items, and `has_more` is true if entries remain beyond those
  200.
- `has_more` is false when `limit == 0` or `offset >= total`. Since zero limit
  can produce `has_more == false` while entries remain, consumers should use a
  positive limit when paging.
- Advance by the number of items actually returned (`offset += items.len()`),
  not by the originally requested limit.

`get_history_page_with_meta` is read-only, performs no storage writes, emits
no events, and never mutates history.

### Choosing a page size and using `has_more`

- Request 50 to 200 entries per page. 200 (`MAX_PAGE_SIZE`) needs the fewest calls.
- Advance by `items.len()`, never by the requested `limit`, which may be clamped.
- `has_more` describes that call only. New entries can arrive after a `false`.
- Pruning removes the oldest entries and shifts offsets. If `total` shrinks
  between calls, restart from `offset = 0` and de-duplicate.

```text
offset = 0
do { page = get_history_page_with_meta(offset, 200)
     offset += page.items.len() } while (page.has_more)
```

See [PRUNE_INTERACTION.md](PRUNE_INTERACTION.md) and
[HISTORY_PAGE_READ_COST.md](HISTORY_PAGE_READ_COST.md).

## Policy: overflow safety

`offset` and `limit` are `u32`, so the naive computation `offset + limit`
can overflow (e.g. `offset` near `u32::MAX`, or `limit = u32::MAX`). The
implementation therefore uses **saturating addition**:

```rust
let effective_limit = limit.min(MAX_PAGE_SIZE);
let end = offset.saturating_add(effective_limit).min(total);
```

Saturation prevents wrapping; the implementation also returns an empty page
before calculating a range when the offset is outside the retained history or
the effective limit is zero. Consumers do not need to pre-validate offsets or
limits for arithmetic safety.

## Policy: ordering & stability

- Entries are returned in **insertion order** (oldest first); the contract
  never reorders history.
- For an unchanged retained history, identical `(offset, limit)` inputs
  produce identical slices. Pagination is not a snapshot: if entries are
  pruned between calls, offsets refer to the new oldest retained entry and a
  consumer may miss or repeat entries. `has_more` is also only a read-time
  indication; later appends or pruning can change what a subsequent call sees.
- The accessor is **read-only**: it performs no storage writes, emits no
  events, and never mutates history. It is safe to call repeatedly.

## Consumer example

Use a positive fixed page size at or below 200. This language-neutral example
uses the metadata accessor and advances by the number of entries received:

```text
limit = 200
offset = 0
while true:
    page = get_history_page_with_meta(offset, limit)
    process(page.items)
    if not page.has_more or page.items is empty:
        break
    offset = offset + length(page.items)
```

For example, if `total` is 450 and a consumer requests `limit = 500` on each
call, the contract returns 200 items with `has_more = true`; the next offsets
are 200 and 400, and the final page contains 50 items with `has_more = false`.

To run the contract's pagination tests:

```sh
cargo test -p apexchainx_calculator --lib get_history_page_with_meta
```

This loop reads the history as it exists on each call, not from a fixed
snapshot. For a consistent historical export, account for pruning while
syncing; see the [pruning interaction policy](PRUNE_INTERACTION.md).

## Canonical source of truth

The contract entrypoints in `apexchainx_calculator/src/lib.rs` and helpers in
`apexchainx_calculator/src/history.rs` are canonical. If this document and the
code disagree, update the document and add or adjust a focused test. The
executable pagination specification lives in `apexchainx_calculator/src/spec.rs`
and is covered by the fuzz-spec tests; see [fuzzing guarantees](FUZZING_GUARANTEES.md).
The TypeScript mirror uses the generated page-size constant; see the
[TypeScript parity contract](TS_PARITY_CONTRACT.md).
