# Storage-Version Upgrade Playbook

> **Issue:** [#247](https://github.com/ApexChainx/ApexChainx-Contracts/issues/247)
> **Status:** Active
> **Applies to:** `apexchainx_calculator` contract crate

This document is the operator playbook for executing a storage-version upgrade
on the `apexchainx_calculator` Soroban contract. It covers preflight checks,
migration execution, post-upgrade verification, and rollback expectations for
any upgrade that changes the on-chain storage schema.

---

## Table of Contents

- [1. When to Use This Playbook](#1-when-to-use-this-playbook)
- [2. Roles](#2-roles)
- [3. Preflight Checklist](#3-preflight-checklist)
- [4. Execution: Running the Migration](#4-execution-running-the-migration)
- [5. Post-Upgrade Verification](#5-post-upgrade-verification)
- [6. Rollback](#6-rollback)
- [7. Code References](#7-code-references)
- [8. Upgrade History Log](#8-upgrade-history-log)

---

## 1. When to Use This Playbook

Follow this playbook whenever:

- The `STORAGE_VERSION` constant in [`apexchainx_calculator/src/lib.rs`](../apexchainx_calculator/src/lib.rs) has been **incremented** in
  a new contract binary.
- A new migration arm has been added to the `migrate()` function.
- A new storage key has been introduced that existing deployments do not yet
  have in their on-chain state.
- The `RESULT_SCHEMA_VERSION` has changed (breaking change to `SLAResult`).

**You do not need this playbook for:**

- Additive changes that do **not** require a storage schema migration (e.g.,
  adding a new read-only view function).
- Configuration value changes via `set_config` — those are regular admin
  operations, not storage upgrades.

---

## 2. Roles

| Role | Responsibility |
|------|---------------|
| **Admin** | Calls `migrate()`, pauses/unpauses the contract, verifies migration |
| **Backend Operator** | Verifies version handshake via `get_version_info()`, monitors events |
| **Release Engineer** | Deploys the new WASM binary, coordinates upgrade window |

All migration operations require the **admin** key. The operator role cannot
execute migration.

---

## 3. Preflight Checklist

Complete these steps **before** deploying the new contract binary.

### 3.1 Confirm the New Binary Is Correct

```bash
# Verify the WASM checksum matches the release manifest
sha256sum -c <(curl -sL https://github.com/ApexChainx/ApexChainx-Contracts/releases/latest/download/manifest.sha256)

# Confirm the release source and manifest specify the intended STORAGE_VERSION.
# After the new binary is installed, get_migration_state() reports its expected_version.
```

### 3.2 Take a Pre-Upgrade Snapshot

Record the current on-chain state before any migration:

```bash
# Set these for the target network and deployed calculator contract.
export CONTRACT_ID="..."
export NETWORK="..."
export SOURCE_ACCOUNT="..."
export ADMIN_ACCOUNT="..."
export ADMIN_ADDRESS="..."
export OPERATOR_ACCOUNT="..."
export OPERATOR_ADDRESS="..."

# Capture these outputs securely with the release record:
soroban contract invoke --id "$CONTRACT_ID" --source-account "$SOURCE_ACCOUNT" --network "$NETWORK" -- get_config_snapshot
soroban contract invoke --id "$CONTRACT_ID" --source-account "$SOURCE_ACCOUNT" --network "$NETWORK" -- get_config_version_hash
soroban contract invoke --id "$CONTRACT_ID" --source-account "$SOURCE_ACCOUNT" --network "$NETWORK" -- get_stats
soroban contract invoke --id "$CONTRACT_ID" --source-account "$SOURCE_ACCOUNT" --network "$NETWORK" -- get_full_audit_state
soroban contract invoke --id "$CONTRACT_ID" --source-account "$SOURCE_ACCOUNT" --network "$NETWORK" -- get_migration_state
```

Save these values. They serve as the **rollback reference** if the migration
must be reverted.

### 3.3 Pause the Contract

```bash
soroban contract invoke --id "$CONTRACT_ID" --source-account "$ADMIN_ACCOUNT" \
  --network "$NETWORK" -- pause --caller "$ADMIN_ADDRESS" \
  --reason "Storage upgrade; pre-upgrade snapshot captured"
```

This blocks `calculate_sla` and other operations guarded by the pause state.
Read-only views (`get_version_info`, `get_config`, `healthcheck`, etc.) remain
available. Admin lifecycle calls such as `unpause()` and `migrate()` remain
available so operators can complete or recover the upgrade.

`migrate()` itself remains callable while paused; it uses the admin check
directly so it can also migrate unversioned state.

Verify the pause:

```bash
soroban contract invoke --id "$CONTRACT_ID" --source-account "$SOURCE_ACCOUNT" \
  --network "$NETWORK" -- is_paused
soroban contract invoke --id "$CONTRACT_ID" --source-account "$SOURCE_ACCOUNT" \
  --network "$NETWORK" -- get_pause_info
```

### 3.4 Verify Backend Readiness

Use `get_migration_state()` to compare the on-chain version with the version
expected by the newly installed binary:

- `stored_version` is the **old** version (pre-migration)
- `expected_version` is the new binary's storage version
- `needs_migration` is `true`

`get_version_info()` is useful after migration; it reports the stored storage
version and result schema, but not `expected_version`. Use
`get_migration_state()` for the migration decision.

If `needs_migration` is `false`, the storage version is already current —
skip to verification.

### 3.5 Confirm No In-Flight Operations

Ensure no `calculate_sla` calls are in progress. The pause in step 3.3
prevents new calls; wait for any in-flight transactions to finalise.

---

## 4. Execution: Running the Migration

### 4.1 Call `migrate()`

The admin calls the `migrate` entrypoint:

```rust
// Contract entrypoint signature:
pub fn migrate(env: Env, caller: Address) -> Result<(), SLAError>
```

Invoke it with the admin as the contract argument and use an admin-capable
source account:

```bash
soroban contract invoke --id "$CONTRACT_ID" --source-account "$ADMIN_ACCOUNT" \
  --network "$NETWORK" -- migrate --caller "$ADMIN_ADDRESS"
```

**What `migrate()` does:**

1. Reads the current `stored_version` from on-chain storage (key: `VER`)
2. If `stored_version == STORAGE_VERSION`, returns `Ok(())` (idempotent no-op)
3. If `stored_version > STORAGE_VERSION`, returns `VersionMismatch` (binary is
   older than state — this is a rollback attempt; see §6)
4. Applies each migration step sequentially (`v0→v1`, `v1→v2`, …)
5. Each step reads old state, writes new state, then bumps the version
6. After all steps, verifies `current == STORAGE_VERSION`
7. Emits a `migrate_done` event with `(old_version, new_version)`

**Current migration path (as of v5):**

| Step | From | To | Action |
|------|------|----|--------|
| v0→v1 | `0` | `1` | Calls `init_missing_storage_defaults()` to populate any missing keys (PAUSED, STATS, history, config, custom config) and stamps `STORAGE_VERSION = 1` |
| v1→v2 | `1` | `2` | Backfills `HISTORY_LEN` from the stored history vector (#463) |
| v2→v3 | `2` | `3` | Converts the legacy `HIST` vector to the sharded layout (`HISTE`/`HISTI`/`HISTH`/`HISTT`, #580/#581/#582) and backfills `CFGCNT` (#606) |
| v3→v4 | `3` | `4` | Adds `LCFGUPDA` (config-update actor attribution, #671). No data backfill: pre-v4 update sequences report `actor: None` until the next config change |
| v4→v5 | `4` | `5` | Advances the storage version with the event ABI generation-2 rollout (#497, #675); history and config attribution are preserved |

Future upgrades must append a new sequential migration arm in `lib.rs` and
document its data effects and reversibility here.

### 4.2 Expected Errors

| Error | Meaning | Action |
|-------|---------|--------|
| `NotInitialized` | Contract was never deployed | Verify the contract address is correct |
| `Unauthorized` | Caller is not the admin | Ensure the admin key is used |
| `VersionMismatch` | `stored > STORAGE_VERSION` (the binary is older than stored state) | Stop. Do not retry with that binary or downgrade further; use the rollback decision gates in §6 |

### 4.3 Idempotency

Calling `migrate()` when the storage version is already current is safe:
it returns `Ok(())` immediately without mutating state. You can re-invoke it
after a successful migration without side effects. This no-op does not emit a
second `migrate_done` event; the event is emitted only after a real migration.

---

## 5. Post-Upgrade Verification

### 5.1 Confirm Migration State

```bash
# Invoke get_migration_state() using the same contract and network:
soroban contract invoke --id "$CONTRACT_ID" --source-account "$SOURCE_ACCOUNT" \
  --network "$NETWORK" -- get_migration_state
# Expected StorageVersionInfo:
# {
#   "stored_version": <new_version>,
#   "expected_version": <new_version>,
#   "needs_migration": false
# }
```

Or use the combined version handshake:

```bash
# Invoke get_version_info() after the storage version is current:
soroban contract invoke --id "$CONTRACT_ID" --source-account "$SOURCE_ACCOUNT" \
  --network "$NETWORK" -- get_version_info
# Expected VersionInfo:
# {
#   "storage_version": <new_version>,
#   "result_schema_version": <unchanged_or_new>,
#   "needs_migration": false,
#   "is_paused": true,       # still paused from preflight
#   "contract_name": "sla_calc"
# }
```

`needs_migration` must be `false`.

### 5.2 Verify Backend Handshake

The backend should re-call `get_version_info()` and confirm:

- `storage_version` matches the new expected version
- `result_schema_version` is compatible with the backend's parser
- `needs_migration == false`

### 5.3 Verify Configuration Integrity

```bash
# Confirm the pre-upgrade config snapshot matches the post-upgrade snapshot:
soroban contract invoke --id "$CONTRACT_ID" --source-account "$SOURCE_ACCOUNT" --network "$NETWORK" -- get_config_snapshot
soroban contract invoke --id "$CONTRACT_ID" --source-account "$SOURCE_ACCOUNT" --network "$NETWORK" -- get_config_version_hash
soroban contract invoke --id "$CONTRACT_ID" --source-account "$SOURCE_ACCOUNT" --network "$NETWORK" -- get_config_bundle
soroban contract invoke --id "$CONTRACT_ID" --source-account "$SOURCE_ACCOUNT" --network "$NETWORK" -- get_full_audit_state
```

The `config_version_hash` should be identical to the pre-upgrade value
(migration does not modify configuration).

### 5.4 Smoke Test a Read-Only Calculation

```bash
# This read-only calculation bypasses the pause guard:
soroban contract invoke --id "$CONTRACT_ID" --source-account "$SOURCE_ACCOUNT" \
  --network "$NETWORK" -- calculate_sla_view \
  --outage_id SMOKE_TEST --severity critical --mttr_minutes 10
```

This verifies the calculation path works with the new storage schema.

### 5.5 Unpause the Contract

```bash
soroban contract invoke --id "$CONTRACT_ID" --source-account "$ADMIN_ACCOUNT" \
  --network "$NETWORK" -- unpause \
  --caller "$ADMIN_ADDRESS"
```

Verify:

```bash
soroban contract invoke --id "$CONTRACT_ID" --source-account "$SOURCE_ACCOUNT" \
  --network "$NETWORK" -- is_paused
```

### 5.6 Submit a Canary Calculation

Submit a single `calculate_sla` with a unique `outage_id` to confirm the full
mutating path works end-to-end:

```bash
CANARY_ID="UPG$(date +%s)"
soroban contract invoke --id "$CONTRACT_ID" --source-account "$OPERATOR_ACCOUNT" \
  --network "$NETWORK" -- calculate_sla \
  --caller "$OPERATOR_ADDRESS" --outage_id "$CANARY_ID" \
  --severity low --mttr_minutes 5
```

Check the emitted `sla_calc` event and verify the result is appended to
history (`get_history()`).

### 5.7 Monitor Events

Watch for the `migrate_done` event emitted during migration, and confirm no
unexpected `stats_sat` or error events follow during the canary calculation.

### 5.8 Verification Commands and Rollback Gates

Run once before the upgrade and once after `migrate()`, then compare:

```bash
for view in get_migration_state get_config_version_hash get_stats get_contract_info; do
  stellar contract invoke --id "$CONTRACT_ID" --network testnet --source "$ADMIN" -- "$view"
done
```

| Gate | Continue when | Otherwise |
|------|---------------|-----------|
| Before deploy | Snapshot saved and `is_paused` is `true` | Stop; nothing has changed yet |
| New binary live, before `migrate()` | `needs_migration` is `true` | Redeploy the previous binary (§6.2) |
| After `migrate()` | `needs_migration` is `false`; config hash and stats unchanged | Stay paused and ship a fixed binary |
| After canary | One `sla_calc` event and one new history entry | Pause again and ship a fixed binary |

Once `migrate()` succeeds the stored version has moved, so the previous binary
fails with `VersionMismatch`. From then on, fix forward instead of rolling back.

---

## 6. Rollback and recovery decisions

### 6.1 Decision gates

Do not treat rollback as an automatic response to a failed post-upgrade check.
First determine whether the binary changed, whether `migrate()` committed, and
whether any migration step transformed or removed data.

| Observed state | Decision |
|---|---|
| New binary was not installed, or migration was not submitted | Keep the prior deployment and investigate. No storage rollback is needed. |
| `migrate()` failed and the invocation did not commit | Keep the contract paused. Read `get_migration_state()` and inspect the failure before retrying with the intended binary. |
| Migration succeeded and verification passed | Continue the post-upgrade gates; unpause only after the backend handshake and state checks pass. |
| Migration succeeded but verification failed | Keep the contract paused. Compare against the saved snapshot and diagnose. Prefer a forward fix with a binary that supports the stored version. Do not blindly install an older binary. |
| `stored_version > STORAGE_VERSION` | The deployed binary is too old for storage. Stop writes and deploy a compatible binary; do not call `migrate()` from the older binary. |

### 6.2 Safe recovery procedure

1. **Keep the contract paused.** Do not unpause while state or compatibility
   is uncertain.

2. Read migration and operational state using the currently installed binary:
   ```bash
   soroban contract invoke --id "$CONTRACT_ID" --source-account "$SOURCE_ACCOUNT" \
     --network "$NETWORK" -- get_migration_state
   soroban contract invoke --id "$CONTRACT_ID" --source-account "$SOURCE_ACCOUNT" \
     --network "$NETWORK" -- get_contract_state_fingerprint
   ```

3. If migration has not committed, correct the deployment or retry only after
   confirming the expected binary and admin authorization.

4. If migration has committed, compare the state with the pre-upgrade snapshot
   and evaluate a forward repair. Only consider a binary downgrade if its
   `STORAGE_VERSION` is **not lower than the stored version** and the
   migration's data effects are known to be compatible with that binary.
   Verify any replacement WASM against its release manifest:
   ```bash
   sha256sum -c manifest.sha256
   ```

5. Re-run the handshake and integrity checks in §5. Unpause only after
   `needs_migration == false`, the state matches the approved recovery plan,
   and the backend confirms compatibility.

### 6.3 Rollback Invariant

> **Storage versions are monotonic.** The `STORAGE_VERSION` constant in code
> must never be lower than the version stamped in on-chain storage. The
> migration harness rejects `stored > STORAGE_VERSION` with
> `VersionMismatch`. This invariant is enforced by
> [`ts/upgradeGuardTests.ts`](../ts/upgradeGuardTests.ts) (see
> `assertRollbackInvariant`).

**After a version bump is committed, the previous binary may be unusable.**
The migration harness rejects `stored > STORAGE_VERSION` with
`VersionMismatch`, and versioned endpoints remain gated. A binary rollback is
safe only when its `STORAGE_VERSION` is at least the currently stored version
and its code can correctly interpret all storage transformations already
applied. A matching version number alone is not proof of that compatibility.

### 6.4 Data Written During Migration

Migration steps have different reversibility properties:

- v0→v1 initializes missing keys to deterministic defaults.
- v1→v2 derives `HISTORY_LEN` from the existing history vector.
- v2→v3 converts the legacy history vector to sharded entries and removes the
  old `HIST` key. This is a data transformation, not an additive-only step.
- v3→v4 and v4→v5 advance the version stamp; the v4→v5 release preserves
  history and config attribution.

Before any future migration that transforms or removes data, document a
recovery/compatibility path in the history table (§8). The snapshot in §3.2 is
a comparison point, not an automatic restore mechanism.

---

## 6.5 Version Posture & Co-Bump Rules (#497)

The contract exposes a multi-surface version posture through
[`get_contract_info`](../apexchainx_calculator/src/contract_info.rs):

| Surface | Field | Source |
|---------|-------|--------|
| Contract release | `contract_version` | Derived from `CARGO_PKG_VERSION` (dots → underscores) |
| Storage schema | `storage_version` | `STORAGE_VERSION` in `lib.rs` |
| Result encoding | `result_schema_version` | `RESULT_SCHEMA_VERSION` in `lib.rs` |
| Event ABI | `event_version` | `event_schema::EVENT_VERSION` |
| Per-outage recalc cap | `max_recalcs_per_outage` | `MAX_RECALCS_PER_OUTAGE` in `lib.rs` |

These surfaces evolve independently, but **breaking event changes are
coordinated releases**. Bumping the event ABI generation (`EVENT_VERSION`
`"v1" → "v2"` **and** `EVENT_ABI_GENERATION` `1 → 2`, in the same commit)
MUST be accompanied by:

1. A `STORAGE_VERSION` / `RESULT_SCHEMA_VERSION` at least the value in
   `event_schema::EVENT_ABI_TO_SCHEMA_VERSION` for that generation. A breaking
   event change can never ship on an unchanged storage schema or unchanged
   result schema.
2. A documented release note in `CHANGELOG.md` under `[Unreleased]` describing
   the event-ABI change and its consumer impact.
3. An update to the event payload schemas in `event_schema.rs` and to
   `docs/CONTRACT_SHAPE_CHANGE_CHECKLIST.md`.

### Enforcement

- `contract_info::test_event_abi_cobump_invariant` fails CI if the current
  generation's schema requirement is not met.
- `contract_status`-type consumers should check `get_contract_info()` once at
  startup and treat `event_version` + `result_schema_version` + `storage_version`
  as a single compatibility tuple that must all match the backend's parser.
- The recalculation cap is exported on the same object as
  `max_recalcs_per_outage` (source: `MAX_RECALCS_PER_OUTAGE`), so the cap a
  backend assumes always comes from the deployed binary, never a doc copy (#596).

---

## 7. Code References

| Concept | Location | Description |
|---------|----------|-------------|
| `STORAGE_VERSION` constant | [`apexchainx_calculator/src/lib.rs`](../apexchainx_calculator/src/lib.rs) | The version this binary expects (currently `5`) |
| `STORAGE_VERSION_KEY` | `lib.rs` | On-chain storage key `VER` |
| `migrate()` entrypoint | `lib.rs` | Admin-gated migration harness with sequential step application |
| `init_missing_storage_defaults()` | `lib.rs` | Idempotent initialisation of missing keys for v0→v1 migration |
| `StorageVersionInfo` struct | `lib.rs` | Return type of `get_migration_state()` |
| `VersionInfo` struct | `lib.rs` | Combined version handshake for backend startup |
| `HealthcheckResult` struct | `lib.rs` | Read-only readiness probe for load balancers |
| `check_version()` guard | `lib.rs` | Enforced on all mutating and most read-only entrypoints |
| `read_storage_version()` | [`apexchainx_calculator/src/storage_version.rs`](../apexchainx_calculator/src/storage_version.rs) | Reads on-chain version, returns `None` if uninitialised |
| `is_migration_complete()` | `storage_version.rs` | Checks the `MIGRATED` flag |
| `build_negotiation_info()` | [`apexchainx_calculator/src/version_negotiation.rs`](../apexchainx_calculator/src/version_negotiation.rs) | Builds `VersionNegotiationInfo` for multi-contract compatibility checks |
| `negotiate_contract_versions()` | `version_negotiation.rs` | Cross-contract version compatibility negotiation |
| `classifyVersion()` | [`ts/upgradeGuardTests.ts`](../ts/upgradeGuardTests.ts) | TypeScript reference implementation of version classification |
| `assertRollbackInvariant()` | `upgradeGuardTests.ts` | Enforces monotonic version progression |
| `EVENT_VERSION` / `EVENT_ABI_GENERATION` | [`event_schema.rs`](../apexchainx_calculator/src/event_schema.rs) | Event-ABI version symbol & numeric generation (#497) |
| `EVENT_ABI_TO_SCHEMA_VERSION` | `event_schema.rs` | Required schema posture per event-ABI generation (#497) |
| `test_event_abi_cobump_invariant` | [`contract_info.rs`](../apexchainx_calculator/src/contract_info.rs) | Enforces the co-bump rule (#497) |
| Cross-Contract Deployment Checklist | [`docs/CROSS_CONTRACT_DEPLOYMENT_CHECKLIST.md`](CROSS_CONTRACT_DEPLOYMENT_CHECKLIST.md) | Pre/post-deployment compatibility verification |
| Contract API Compatibility | [`docs/CONTRACT_API_COMPATIBILITY.md`](CONTRACT_API_COMPATIBILITY.md) | Stable API signature specification for backend consumers |

---

## 8. Upgrade History Log

| Date | From | To | Binary Change | Migration Steps | Reversible? |
|------|------|----|---------------|-----------------|-------------|
| Initial | — | v1 | Initial deployment (`initialize`) | N/A (fresh deploy) | N/A |
| v1 migration | v1 | v2 | Backfill `HISTORY_LEN` | Derive count from legacy history | Yes, source data retained |
| v2 migration | v2 | v3 | Shard history; backfill `CFGCNT` | Convert `HIST`, remove legacy vector | Not by binary downgrade alone |
| v3 migration | v3 | v4 | Add config-update actor attribution key | Version stamp; no fabricated attribution | Yes, existing metadata preserved |
| v4 migration | v4 | v5 | Event ABI generation-2 posture | Version stamp; preserve history and attribution | Yes, subject to binary compatibility |

**Instructions for future upgrades:**

When adding a new migration arm in `lib.rs`, also:

1. Increment `STORAGE_VERSION`
2. Add a migration arm `if current == <old> { ... }` in `migrate()`
3. Document the step in this table
4. Update `classifyVersion()` in `ts/upgradeGuardTests.ts` if the version
   classification logic changed
5. Run the upgrade guard tests:
   ```bash
   npx ts-node ts/upgradeGuardTests.ts
   ```
6. Update `docs/CROSS_CONTRACT_DEPLOYMENT_CHECKLIST.md` if the migration
   affects cross-contract interfaces
