# Storage Key Migration Checklist

> **When to use:** Any PR that adds, removes, or renames a storage-key
> `Symbol`, or changes what an existing key stores.

Storage keys are permanent on-chain identifiers. A key added today must be
readable (or safely absent) by every future contract version. The current
storage schema is version 5; see [the key policy](RESERVED_KEYS_POLICY.md) and
the versioned key-set guard in
[`storage_key_invariant_tests.rs`](../apexchainx_calculator/src/storage_key_invariant_tests.rs).

## Checklist

- [ ] **Define the key centrally.** Add a documented `const *_KEY: Symbol` to
  the Storage Keys block in `apexchainx_calculator/src/lib.rs`. Keep the symbol
  within Soroban's 9-character `symbol_short!` limit and include the originating
  issue in its doc comment.
- [ ] **Choose an unused symbol.** Follow
  [the reserved-key policy](RESERVED_KEYS_POLICY.md), search the existing key
  strings and verify that the new symbol does not alias one already in use.
- [ ] **Update every key inventory.** Add the constant to
  `test_storage_key_namespace_symbols_are_distinct` in
  `apexchainx_calculator/src/tests.rs`, and add its string to
  `api_stability::storage_key_symbols()` and the current snapshot in
  `storage_key_invariant_tests.rs`. Update the registry count in
  `api_stability.rs` as well. These inventories serve different checks; do not
  update only the collision test.
- [ ] **Bump the storage schema version.** Adding or removing a registered
  storage key changes the schema. Increment `STORAGE_VERSION`, add the next
  sequential migration arm to `migrate()` in `lib.rs`, and update the
  version-pinned key snapshot in the same commit. Preserve the older snapshot
  as historical context when advancing it. See
  [`schema_migration_tests.rs`](../apexchainx_calculator/src/schema_migration_tests.rs).
- [ ] **Initialize state where needed.** If the key must exist on fresh
  deployments, initialize it in `initialize()`. If older deployments need a
  value backfilled, transform or initialize it in the new migration arm before
  bumping that arm's version. If absence is intentionally valid, make every
  read use a documented default and write lazily; do not add a pointless
  backfill.
- [ ] **Test migration behavior.** Extend the migration tests to synthesize the
  prior version, verify the expected value/state after migration, and check
  idempotency. Run the focused key and migration tests below.
- [ ] **Document removal/renames.** Treat a rename as adding a new key and
  removing the old one: copy the old value to the new key before removing the
  old key. Record removals in `CHANGELOG.md` and update the
  [reserved-key policy](RESERVED_KEYS_POLICY.md).

## Worked example: adding a key

Suppose a future feature adds a last-audit timestamp stored as a `u64`. This is
a hypothetical key, not a change made by this documentation issue. The
following `AUDITTS` spelling is illustrative; first verify that the exact
symbol is unused.

1. Define the key in `lib.rs`:

   ```rust
   /// Last audit checkpoint timestamp. (replace with the feature issue)
   pub(crate) const LAST_AUDIT_TS_KEY: Symbol = symbol_short!("AUDITTS");
   ```

2. Add `LAST_AUDIT_TS_KEY` to the `keys` array and the key/value comment in
   `test_storage_key_namespace_symbols_are_distinct` in `tests.rs`. This makes
   the pairwise collision assertion exercise the new symbol.

3. Add `"AUDITTS"` to `api_stability::storage_key_symbols()`, update its
   declared key count and stability assertion, and add the full new set as the
   snapshot for the new storage version in `storage_key_invariant_tests.rs`.
   Keep the previous version's snapshot for auditability.

4. Bump `STORAGE_VERSION` from 5 to 6 and add the v5-to-v6 migration arm. For
   this example the timestamp defaults to zero on old deployments:

   ```rust
   if current == 5 {
       let instance = env.storage().instance();
       if !instance.has(&LAST_AUDIT_TS_KEY) {
           instance.set(&LAST_AUDIT_TS_KEY, &0u64);
       }
       instance.set(&STORAGE_VERSION_KEY, &6u32);
       current = 6;
   }
   ```

   Also initialize `LAST_AUDIT_TS_KEY` to `0u64` in `initialize()` so fresh
   deployments have the same default. If the feature instead treats an absent
   key as zero and creates it only on first use, document that and omit the
   backfill.

5. Add assertions to the migration tests for the timestamp default and
   idempotency, then run:

   ```sh
   cargo test -p apexchainx_calculator --lib test_storage_key_namespace_symbols_are_distinct
   cargo test -p apexchainx_calculator --lib storage_key_invariant_tests
   cargo test -p apexchainx_calculator --lib schema_migration_tests
   ```

This example shows all affected registries and tests; a collision test entry
alone does not complete a storage-key addition.

## Quick decision table

| Scenario | Action required |
|----------|----------------|
| Add a storage key | Bump `STORAGE_VERSION`; update the migration arm, key registry, current version snapshot, collision test, and fresh initialization/backfill as needed |
| Key may be absent on upgraded contracts | Ensure reads default safely; the key-set/schema version still changes, but a value backfill may be unnecessary |
| Rename a key | Bump the schema; copy old value to new key in migration, then remove old; update all inventories |
| Remove a key | Bump the schema; clean up legacy state in migration and document removal in `CHANGELOG.md` and the reserved-key policy |
