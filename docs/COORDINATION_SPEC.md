# Coordination Spec

How the SLA calculator and its peer contracts handle failure and retries.
Source: [`cross_contract_safety.rs`](../apexchainx_calculator/src/cross_contract_safety.rs) and
[`version_negotiation.rs`](../apexchainx_calculator/src/version_negotiation.rs).

## Failure modes

| Call status | Meaning | Compensation recorded | Caller action |
|---|---|---|---|
| `Success` | Peer returned a value | Yes | Continue |
| `RecoverableError` | Peer answered, but the value could not be used | Yes | Inspect, then retry or roll back |
| `FatalError`, `DispatchFailed` | Call failed, or was refused before dispatch | No | Call `rollback_all()` |

- `call()` refuses to run at 32 pending compensations, or when the compensation
  names the same function as the call itself.
- `rollback_all()` runs compensations newest first and **ignores their results**,
  so check peer state afterwards. `finalize()` drops them once the workflow succeeds.

## Idempotency

- Peers must make both the action and its compensation safe to repeat.
- Repeating `calculate_sla` with the same outage, MTTR and severity config returns
  the stored result. A different MTTR fails with `DuplicateOutageInput`.
- Correlation IDs are tracing hints and can collide within a ledger. Never use
  them to de-duplicate; use network, contract, ledger and full outage ID.

See also [CROSS_CONTRACT_DEPLOYMENT_CHECKLIST.md](CROSS_CONTRACT_DEPLOYMENT_CHECKLIST.md).
