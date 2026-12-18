//! Contract-level operational metrics.
//!
//! This module exposes deterministic metrics that help operators
//! understand history retention behaviour and estimate storage growth.
//!
//! Metrics are read-only and never modify contract state.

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
