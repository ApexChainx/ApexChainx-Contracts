# SLA Operations Validation Modules

This document describes the workspace validation helpers under
`apexchainx_calculator/src/sla_operations/validation/` and how to use them safely.

## Scope and boundaries

- Workspace-only, additive helpers. No core contract ABI/storage/event changes.
- Pure, deterministic, `no_std`-compatible Rust (no storage reads, no randomness, no I/O).
- Use these helpers before report/aggregation logic to fail fast on bad inputs.

## Modules

| Module | Path | Purpose |
|---|---|---|
| `aggregation_inputs` | `src/sla_operations/validation/aggregation_inputs.rs` | Validates record batches and counter pairs before aggregation. |
| `report_windows` | `src/sla_operations/validation/report_windows.rs` | Validates report time windows and bucket sizing. |
| `invariants` | `src/sla_operations/validation/invariants.rs` | Checks output invariants (bps bounds, count/share totals, net consistency, ordering). |
| `threshold_bounds` | `src/sla_operations/validation/threshold_bounds.rs` | Validates inclusive threshold ranges and value-in-range checks. |
| `identifiers` | `src/sla_operations/validation/identifiers.rs` | Identifier validation helpers for workspace inputs. |
| `mttr_input` | `src/sla_operations/validation/mttr_input.rs` | MTTR input validation helpers. |
| `severity_names` | `src/sla_operations/validation/severity_names.rs` | Severity-name validation helpers. |

(`mod.rs` re-exports the validation surface for the workspace.)

## Error/result conventions

- Validators return `Result<_, E>` (or `Result<(), E>`) with small, copyable error enums.
- Errors are explicit and ordered deterministically (first failing rule wins as documented per module).
- No panics for caller-controlled inputs.
- Checked/saturating arithmetic is used only where documented (e.g., net check uses `checked_sub`).

### Key error types

- `aggregation_inputs::InputError`  
  `Empty`, `TooManyRecords`, `EmptyOutageId`, `EmptySeverity`, `ZeroThreshold`, `DuplicateOutageId`, `ViolationsExceedTotal`.
- `report_windows::WindowError`  
  `InvertedRange`, `EmptyRange`, `TooLong`, `ZeroBucket`, `BucketLargerThanWindow`, `TooManyBuckets`.
- `invariants::InvariantError`  
  `BpsOutOfRange`, `CountMismatch`, `SharesExceedWhole`, `NetMismatch`, `NotStrictlyAscending`.
- `threshold_bounds::ThresholdBoundsError`  
  `NonAscending`, `EmptySpan`, `BelowLowerBound`, `AboveUpperBound`.

## Usage examples

```rust
use crate::sla_operations::validation::aggregation_inputs::{
    validate_counters, validate_records, AggregationRecord,
};
use crate::sla_operations::validation::report_windows::validate_buckets;

let records = [
    AggregationRecord { outage_id: "O-1", severity: "high", mttr_minutes: 20, threshold_minutes: 30 },
    AggregationRecord { outage_id: "O-2", severity: "low", mttr_minutes: 10, threshold_minutes: 60 },
];
validate_records(&records)?;
validate_counters(2, 1)?; // (total, violations)

let buckets = validate_buckets(1_700_000_000, 1_700_086_400, 86_400)?; // 1 day buckets
assert_eq!(buckets, 1);
# Ok::<(), crate::sla_operations::validation::aggregation_inputs::InputError>(())
```

```rust
use crate::sla_operations::validation::invariants::{check_bps, check_net, check_shares_within_whole};

check_bps(9_999)?;
check_shares_within_whole(&[3_333, 3_333, 3_333])?; // <= 10_000
check_net(1_000, 250, 750)?;
# Ok::<(), crate::sla_operations::validation::invariants::InvariantError>(())
```

## Constraints (must hold)

- Deterministic results for identical inputs.
- No side effects; no contract state access.
- Do not duplicate/replace core contract validation in `lib.rs` or other stabilized modules.
- Keep public behavior additive; extend with new helpers/tests inside this workspace only.
