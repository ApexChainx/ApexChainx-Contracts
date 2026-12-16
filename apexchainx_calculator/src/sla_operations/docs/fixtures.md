# SLA Operations Fixtures

This guide documents the deterministic fixture builders available under
`apexchainx_calculator/src/sla_operations/fixtures/` and how to use them in
workspace tests.

## Scope

- Applies to `apexchainx_calculator/src/sla_operations/**` only.
- Fixtures are pure data constructors (no storage access, no randomness, no I/O).
- Fixtures use `soroban_sdk` types (`Env`, `Symbol`, `Vec`) and are `no_std` compatible.

## Available fixture modules

| Module | Path | Primary types |
|---|---|---|
| `policy_snapshots` | `src/sla_operations/fixtures/policy_snapshots.rs` | `SLAConfigSnapshot`, `SLAConfigEntry`, `SLAConfig` |
| `report_expectations` | `src/sla_operations/fixtures/report_expectations.rs` | `SLAResult` |

## Policy snapshot fixtures

`policy_snapshots` mirrors canonical contract defaults so tests can reason about
expected outcomes without initializing a contract.

- `default_policy_snapshot(&Env)`  
  Returns the four default severity entries (`critical`, `high`, `medium`, `low`)
  with the same threshold/penalty/reward values seeded by `initialize()`.
- `minimal_policy_snapshot(&Env)`  
  Returns four severities with minimum-valid boundary values (`1,1,1`).
- `single_severity_snapshot(&Env)`  
  Returns only `critical` for partial/lookup-focused tests.

### Example

```rust
#![cfg(test)]
use soroban_sdk::Env;
use crate::sla_operations::fixtures::policy_snapshots::default_policy_snapshot;

#[test]
fn default_snapshot_is_complete() {
    let env = Env::default();
    let snapshot = default_policy_snapshot(&env);
    assert_eq!(snapshot.entries.len(), 4);
    assert_eq!(snapshot.entries.get(0).unwrap().config.threshold_minutes, 15);
}
```

## Report expectation fixtures

`report_expectations` provides deterministic `SLAResult` values for common cases.

- `met_result(&Env)` - representative met SLA (`status = met`, reward payment)
- `violated_result(&Env)` - representative violated SLA (`status = viol`, penalty payment)
- `met_at_boundary_result(&Env)` - boundary case where `mttr == threshold`

Use these to assert report formatting/aggregation behavior without duplicating
result construction logic across tests.

### Example

```rust
#![cfg(test)]
use soroban_sdk::Env;
use crate::sla_operations::fixtures::report_expectations::{met_result, violated_result};

#[test]
fn fixtures_cover_met_and_violated_outcomes() {
    let env = Env::default();
    let met = met_result(&env);
    let violated = violated_result(&env);
    assert!(met.amount > 0);
    assert!(violated.amount < 0);
}
```

## Determinism and boundaries

- Build a fresh `Env::default()` per test.
- Do not mutate or depend on contract storage from fixtures.
- Keep fixture values stable; changing them is a breaking test change.
- When adding fixtures, register modules only under `sla_operations/fixtures/mod.rs`
  and add tests under `sla_operations/tests/`.

## Related docs

- `src/sla_operations/docs/testing.md`
- `src/sla_operations/docs/README.md`
