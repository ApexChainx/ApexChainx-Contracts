# Storage Key Migration Checklist

> **When to use:** Any PR that adds a new `const *_KEY: Symbol` in
> `apexchainx_calculator/src/lib.rs`, removes an existing one, or changes
> what a key stores.

Storage keys are permanent on-chain identifiers. A key added today must be
readable (or safely absent) by every future contract version. Work through
the questions below before marking your PR ready for review.

---

## Checklist

- [ ] **Key is registered.** The new constant is defined in the
  `// Storage Keys` block at the top of `lib.rs` and follows the 9-character
  `symbol_short!` limit. Its doc comment explains what it stores and
  references the originating issue number.

- [ ] **Key fits the naming convention.** Check
  [`docs/RESERVED_KEYS_POLICY.md`](RESERVED_KEYS_POLICY.md) — the symbol
  prefix matches the correct category (e.g. `HIST` for history, `VER` for
  version, `CFG` for config). No existing key uses the same symbol string.

- [ ] **Default / absent state is handled.** Every read site uses
  `.get(&KEY).unwrap_or(default)` or returns a meaningful error when the
  key is absent. The contract must behave correctly on deployments that
  pre-date this key.

- [ ] **Migration arm added.** If existing live deployments will not have
  this key, a `if current == N { ... }` arm is added to `migrate()` in
  `lib.rs` that writes the key's initial value and bumps `STORAGE_VERSION`.
  `STORAGE_VERSION` is incremented in the same commit.

- [ ] **`init_missing_storage_defaults` updated.** If the key must be
  present after a fresh `initialize()` call, it is written there too.

- [ ] **Tests cover the migration path.** At minimum: a test following the multi-arm chaining test pattern in `schema_migration_tests.rs` (`test_multi_arm_migration_chaining_and_idempotency`) that calls `migrate()` on a synthesized past contract state, asserts sequential version transition and defaults, and verifies idempotency.

---

## Quick decision table

| Scenario | Action required |
|----------|----------------|
| New key, fresh deploy only | Handle absent gracefully; no migration arm needed |
| New key, must exist on upgraded contract | Add migration arm + bump `STORAGE_VERSION` |
| Key renamed | Treat as remove + add; migration arm copies old → new, then clears old |
| Key removed | Migration arm deletes it; document removal in `CHANGELOG.md` |

---

## Worked example: adding a key

Adding a hypothetical `REGION_KEY` stored as `REGION`, shipped as storage v6:

```rust
pub(crate) const REGION_KEY: Symbol = symbol_short!("REGION"); // lib.rs
pub(crate) const STORAGE_VERSION: u32 = 6;                     // was 5

// migrate(), after the v4 -> v5 arm
if current == 5 {
    env.storage().instance().set(&REGION_KEY, &symbol_short!("global"));
    env.storage().instance().set(&STORAGE_VERSION_KEY, &6u32);
    current = 6;
}
```

Then update the collision tests in the same commit:

1. Add `"REGION"` to `storage_key_symbols()` in `api_stability.rs` and raise its count from 28 to 29.
2. Add a `KEYS_AT_V6` snapshot in `storage_key_invariant_tests.rs` and set `SNAPSHOT_STORAGE_VERSION` to 6.
3. Add the key to `test_storage_key_namespace_symbols_are_distinct` in `tests.rs`.
4. Document it in [RESERVED_KEYS_POLICY.md](RESERVED_KEYS_POLICY.md), then run `just test`.
