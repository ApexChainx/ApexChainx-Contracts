# Cross-Contract Coordination Specification

This specification describes how a backend or coordinator should sequence
operations across independently deployed contracts. It covers the version
handshake and the failure/retry behavior implemented by the calculator's
coordination helpers. It does **not** imply that the calculator automatically
invokes an escrow, settlement, or staking contract.

## 1. Coordination boundary

A coordinated workflow may span multiple Soroban transactions or make several
nested contract calls in one transaction. Do not assume a business workflow is
atomic just because it is initiated together: if a coordinator catches an
intermediate failure and returns success, prior successful side effects remain
unless it explicitly compensates them. Persist a workflow identifier and
progress state outside the contracts (or in the coordinating contract) before
advancing to the next side effect. After a timeout or lost response, reconcile
on-chain state and events before retrying.

The calculator exposes `get_version_negotiation_info()` for its own live
version information. The coordinator reads the equivalent information from
each participant and passes the results to the compatibility rules in
[`version_negotiation.rs`](../apexchainx_calculator/src/version_negotiation.rs).
`negotiate_contract_versions()` is a library helper; it is not itself a
cross-contract RPC or an automatic deployment gate.

## 2. Version handshake and readiness

Before a coordinated rollout or workflow:

1. Read `get_version_negotiation_info()` from every participating contract.
2. Compare each participant using the protocol's compatibility rules:
   - Protocol versions may differ only when each side's minimum-compatible
     version allows the other side.
   - Storage version, result-schema version, and event ABI version must match
     exactly. A mismatch is `Incompatible`, even if protocol versions are
     otherwise compatible.
3. Separately check operational readiness. `Compatible` or `Negotiated` means
   only that the version tuple is compatible; it does not mean a contract is
   ready to process writes.
   - `needs_migration == true`: stop version-dependent operations. If stored
     storage is behind, the contract admin must run `migrate()` and verify
     `get_migration_state()` again. If storage is ahead, deploy a compatible
     binary; do not downgrade blindly.
   - `is_paused == true`: do not submit operations blocked by the pause. Resolve
     the pause through the contract's admin workflow.
4. Proceed only after the handshake is acceptable and each contract's
   migration and pause state meet the workflow's requirements.

Example read-only checks using the repository's Soroban CLI invocation
convention (provide network/credential flags required by the local CLI setup):

```bash
export SLA_CALC_ID="..."
export NETWORK="..."
export SOURCE_ACCOUNT="..."

soroban contract invoke --id "$SLA_CALC_ID" --source-account "$SOURCE_ACCOUNT" \
  --network "$NETWORK" -- get_version_negotiation_info
soroban contract invoke --id "$SLA_CALC_ID" --source-account "$SOURCE_ACCOUNT" \
  --network "$NETWORK" -- get_migration_state
soroban contract invoke --id "$SLA_CALC_ID" --source-account "$SOURCE_ACCOUNT" \
  --network "$NETWORK" -- is_paused
```

The negotiation helper does not use `is_paused` or `needs_migration` when
computing version compatibility. The coordinator must enforce those readiness
checks itself.

## 3. Cross-contract call failures

The shared call wrapper in
[`cross_contract_safety.rs`](../apexchainx_calculator/src/cross_contract_safety.rs)
maps Soroban invocation results to these statuses:

| Status | Meaning | Coordinator response |
|---|---|---|
| `Success` | The target returned successfully. | Record the result and continue. |
| `RecoverableError` | The target returned a contract error. The wrapper supplies the generic `CROSS_CONTRACT_FAILURE` symbol rather than preserving the target error. | Inspect/reconcile the target state and decide whether to stop or retry; do not treat this as success. |
| `FatalError` | The call could not complete normally (for example, target dispatch failed). | Stop the workflow and compensate prior successful calls where safe. |
| `DispatchFailed` | Reserved status for a dispatch failure in the safety model. | Treat as fatal and compensate prior successful calls. |

`requires_rollback()` returns true for `FatalError` and `DispatchFailed`, not
for `RecoverableError`. `CrossContractSafety::call()` registers compensation
for both successful and recoverable calls; callers must interpret a recoverable
result and decide whether the workflow should continue or call
`rollback_all()`. A compensation must be the inverse operation, not a repeat
of the original call.

Compensation is best-effort: `rollback_all()` invokes registered actions in
reverse order and does not surface a failed compensation as a new recoverable
workflow result. A coordinator must therefore verify the resulting state and
alert or enter manual recovery if compensation does not restore the expected
invariant. On full success, call `finalize()` to clear the in-memory
compensation stack.

## 4. Idempotency and retries

Idempotency is operation-specific; the coordination wrapper does not add a
workflow-wide replay key or make target calls idempotent.

| Operation | Retry expectation |
|---|---|
| `migrate()` | Safe to repeat once storage is current; it returns without changing state. A successful version transition emits `migrate_done`; an already-current no-op does not. |
| `freeze_config()` / `unfreeze_config()` | Safe to repeat in the requested state. Repeated calls are no-ops and emit no duplicate transition event. |
| `calculate_sla()` | An exact replay is idempotent while the outage's severity-config generation is unchanged. Reusing an outage ID with conflicting MTTR/threshold inputs in that generation is an error; a config change opens a new generation. See [result payload hashing](./RESULT_PAYLOAD_HASHING.md). |
| Config writes, role changes, and downstream writes | Do not assume that repeating identical arguments is a no-op. Reconcile state and events first; follow the target contract's own idempotency contract. |

For a multi-step workflow, use a stable operation ID, record each completed
step, and make compensations idempotent where possible. If the caller loses a
response, query the relevant state/events before replaying a side effect.
Never infer success solely from a timeout, a generic error symbol, or the
presence of a version-compatible result.

## 5. Related implementation and runbooks

- [`cross_contract_safety.rs`](../apexchainx_calculator/src/cross_contract_safety.rs) — status mapping, rollback helper, compensation depth limits.
- [`version_negotiation.rs`](../apexchainx_calculator/src/version_negotiation.rs) — protocol and exact-schema compatibility rules.
- [`event_correlation.rs`](../apexchainx_calculator/src/event_correlation.rs) — deterministic correlation IDs used to connect workflow events.
- [`coordination_harness.rs`](../apexchainx_calculator/src/coordination_harness.rs) — test-only scenarios; not a deployed coordinator.
- [Cross-contract deployment checklist](./CROSS_CONTRACT_DEPLOYMENT_CHECKLIST.md) — deployment gates.
- [Upgrade playbook](./UPGRADE_PLAYBOOK.md) — calculator migration and rollback decisions.
- [Failure taxonomy](./FAILURE_TAXONOMY.md) — contract failure categories.

Run the focused protocol and rollback-model tests with:

```bash
cargo test -p apexchainx_calculator version_negotiation
cargo test -p apexchainx_calculator cross_contract_safety
cargo test -p apexchainx_calculator coordination_harness
```
