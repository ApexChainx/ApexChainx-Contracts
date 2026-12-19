//! Contract-level operational metrics.
//!
//! This module exposes deterministic metrics that help operators
//! understand history retention behaviour and estimate storage growth.
//!
//! Metrics are read-only and never modify contract state.
//!
//! # Submodules
//!
//! - [`aggregation`] — window rollups via [`aggregation::rollup_u64`].
//! - [`export`] — CSV rendering of the summary counters via
//!   [`export::render_metrics_csv`].
//! - [`history_metrics`] — history retention metric helpers.
//! - [`retention`] — retention decisions via [`retention::should_retain`] and
//!   [`retention::drop_count_for_limit`].
//! - [`retention_stats`] — the [`retention_stats::HistoryRetentionMetrics`]
//!   snapshot struct.
//! - `validation` — validation helpers for metric inputs.
//!
//! # Metric reference
//!
//! ## Summary counters ([`export::render_metrics_csv`])
//!
//! `render_metrics_csv(total, violations, rewards, penalties)` renders a
//! two-line CSV: a header row followed by one data row with four columns.
//!
//! | Column | Meaning |
//! | --- | --- |
//! | `total` | Total number of recorded events in the window. |
//! | `violations` | Events that violated a rule. |
//! | `rewards` | Events that granted a reward. |
//! | `penalties` | Events that applied a penalty. |
//!
//! Example:
//!
//! ```text
//! render_metrics_csv(10, 2, 500, -100)
//! ```
//!
//! produces a header line followed by a data line containing the values
//! `10`, `2`, `500` and `-100` (four comma-separated fields per line).
//!
//! ## Retention snapshot ([`retention_stats::HistoryRetentionMetrics`])
//!
//! | Field | Meaning |
//! | --- | --- |
//! | `protocol_version` | Protocol version the snapshot was taken under. |
//! | `retention_limit` | Configured maximum number of retained entries. |
//! | `retained_entries` | Entries currently kept. |
//! | `pruned_entries` | Entries dropped by retention. |
//! | `total_entries` | `retained_entries + pruned_entries`. |
//! | `retention_ratio_bps` | Retained share in basis points: `0` when `total_entries == 0`, otherwise `retained_entries * 10_000 / total_entries`. |
//!
//! ## Rollup tuple ([`aggregation::rollup_u64`])
//!
//! `rollup_u64(values)` returns `(count, sum, min, max)` over the window:
//!
//! - `count` — number of samples in the window.
//! - `sum` — sum of the samples.
//! - `min` — smallest sample.
//! - `max` — largest sample.
//!
//! Example:
//!
//! ```text
//! rollup_u64(&[2, 10, 4]) == (3, 16, 2, 10)
//! ```
//!
//! # When counters increment and reset
//!
//! - Counters are computed **per retention window**; each window is
//!   independent, so an empty window resets every rollup counter to
//!   `(0, 0, 0, 0)`.
//! - `total_entries` is always `retained_entries + pruned_entries`.
//! - `retention_ratio_bps` is `0` when `total_entries == 0`; otherwise it is
//!   `retained_entries * 10_000 / total_entries`.
//! - [`retention::should_retain`] keeps a record when
//!   `age_secs <= window_secs` (the boundary is retained).
//! - [`retention::drop_count_for_limit`] returns the number of entries to
//!   drop for a limit and saturates at `0` (never underflows).
//!
//! # Related documentation
//!
//! See `docs/ONBOARDING.md` for operator setup and `CONTRIBUTING.md` for
//! contribution guidelines.

pub mod aggregation;
pub mod export;
pub mod history_metrics;
pub mod retention;
pub mod retention_stats;

#[cfg(test)]
mod tests {
    use super::{aggregation::rollup_u64, export::render_metrics_csv, retention::*};
    use crate::version_negotiation::{build_negotiation_info, negotiate_contract_versions, NegotiationOutcome};

    #[test]
    fn test_rollup_export_and_retention_edges() {
        // Each window is independent, so an empty window resets every counter.
        assert_eq!(rollup_u64(&[4, 2, 10]), rollup_u64(&[10, 4, 2]));
        assert_eq!(rollup_u64(&[]), (0, 0, 0, 0));
        let csv = render_metrics_csv(u32::MAX, 0, i128::MAX, i128::MIN);
        assert!(csv.lines().count() == 2 && csv.lines().all(|l| l.split(',').count() == 4));
        assert!(should_retain(0, 0) && !should_retain(1, 0));
        assert_eq!(drop_count_for_limit(u32::MAX, 0), u32::MAX);
    }

    #[test]
    fn test_incompatible_peer_names_the_failing_dimension() {
        let env = soroban_sdk::Env::default();
        let ours = build_negotiation_info(5, 5, false);
        let peers = soroban_sdk::vec![&env, build_negotiation_info(4, 5, false)];
        let result = negotiate_contract_versions(&env, &ours, &peers);
        assert_eq!(result.outcome, NegotiationOutcome::Incompatible);
        assert_eq!(result.mismatches.get(0).unwrap().dimension, soroban_sdk::symbol_short!("storage"));
    }
}
