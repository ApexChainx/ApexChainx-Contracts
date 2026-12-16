# SLA Operations Reporting Modules

This document describes the reporting helpers under
`apexchainx_calculator/src/sla_operations/reporting/`.

## Scope

- Additive, workspace-local documentation for `apexchainx_calculator/src/sla_operations/reporting/**`.
- Reporting helpers are pure/deterministic data transformations (no storage access, no I/O).
- No core contract ABI, storage keys, or event schemas are modified.

## Module map

| Module | Purpose | Key inputs | Output |
|---|---|---|---|
| `sla_summary` | Builds an SLA summary from result records. | `&[SLAResult]` | `SlaSummary` (counts, rates/bps, totals) |
| `settlement_summary` | Aggregates reward/penalty settlement totals. | `&[SLAResult]` | `SettlementSummary` |
| `severity_distribution` | Groups outcomes by severity. | `&[SLAResult]` | severity distribution report structs |
| `outage_analytics` | Per-outage analytics/rollups. | `&[SLAResult]` | outage analytics report structs |
| `telemetry_snapshot` | Snapshot of telemetry-oriented counters/state. | telemetry inputs | telemetry snapshot struct |
| `history_export` | Export-friendly history rows/shape. | history/result records | export payload |
| `compliance_report` | Compliance-oriented derived view. | result records/config context | compliance report |
| `time_series` | Time-bucketed reporting. | timestamped records + window | series/buckets |
| `csv_rows` | CSV row formatting helpers. | report structs | row strings/values |
| `json_models` | JSON-ready model shapes. | report structs | serializable models |
| `metadata` | Report metadata helpers. | report context | metadata structs |
| `status_labels` | Canonical status/label mapping. | status symbols/enums | labels |
| `deltas` | Metric delta/trend computation. | metric values | `MetricDelta`/`Trend` |
| `health_indicators` | Health-level classification from metrics. | `SlaMetrics` | `HealthIndicators` |

(See `reporting/mod.rs` for the authoritative export list.)

## Output structure expectations

- Deterministic ordering: preserve input order unless a module explicitly documents sorting.
- `no_std` compatible types (`soroban_sdk`/alloc primitives where needed).
- Numeric aggregates use explicit integer types; basis-point fields are bounded by invariants (0..=10_000 where applicable).
- Helpers should not panic on caller-controlled inputs; validation belongs in `sla_operations/validation/`.

## Usage pattern

```rust
use crate::sla_operations::reporting::sla_summary::build_sla_summary;
// let records: Vec<SLAResult> = ... (fixtures or test-built data)
let summary = build_sla_summary(&records);
assert_eq!(summary.total_outages, records.len() as u32);
```

## Contributor notes

- Add new reporting modules under `sla_operations/reporting/` and register in `reporting/mod.rs` only.
- Add tests under `sla_operations/tests/` with deterministic `Env::default()` setups.
- Keep behavior additive; do not alter core contract logic or event/storage schemas.
