//! Reporting helpers for SLA operations outputs.
//!
//! Each submodule is independent and deterministic; see its module docs for the
//! data expectations and output format.

pub mod outage_analytics;
pub mod settlement_summary;
pub mod sla_summary;
pub mod telemetry_snapshot;

pub mod compliance_report;
pub mod history_export;
pub mod severity_distribution;
pub mod time_series;

pub mod csv_rows;
pub mod json_models;
pub mod metadata;
pub mod status_labels;

pub mod deltas;
pub mod health_indicators;
pub use deltas::{compute_delta, compute_deltas, MetricDelta, Trend};
pub use health_indicators::{HealthIndicators, HealthLevel, SlaMetrics};

#[cfg(test)]
mod report_output_tests {
    use alloc::string::String;

    use super::outage_analytics::{self, OutageAggregate, OutageRecord};
    use super::sla_summary::{self, SlaOutcome, SlaSummary};

    fn outage(id: &str, severity: &str, mttr: u32, threshold: u32) -> OutageRecord {
        OutageRecord {
            outage_id: String::from(id),
            severity: String::from(severity),
            mttr_minutes: mttr,
            threshold_minutes: threshold,
        }
    }

    fn outcome(severity: &str, met: bool, mttr: u32) -> SlaOutcome {
        SlaOutcome {
            severity: String::from(severity),
            met,
            mttr_minutes: mttr,
        }
    }

    #[test]
    fn empty_history_reports_zeroed_outputs() {
        assert_eq!(
            sla_summary::build_summary(&[]),
            SlaSummary {
                total: 0,
                met: 0,
                violated: 0,
                compliance_bps: 0,
                total_mttr_minutes: 0,
                avg_mttr_minutes: 0,
                worst_mttr_minutes: 0,
            }
        );
        assert_eq!(
            outage_analytics::aggregate(&[]),
            OutageAggregate {
                count: 0,
                total_mttr_minutes: 0,
                min_mttr_minutes: 0,
                max_mttr_minutes: 0,
                over_threshold: 0,
            }
        );
        assert!(outage_analytics::sections_by_severity(&[]).is_empty());
        assert!(outage_analytics::longest_outage(&[]).is_none());
    }

    #[test]
    fn single_outage_history_reports_exact_values() {
        let history = [outage("OUT_A", "high", 30, 30)];
        let summary = sla_summary::build_summary(&[outcome("high", true, 30)]);

        assert_eq!(
            summary,
            SlaSummary {
                total: 1,
                met: 1,
                violated: 0,
                compliance_bps: 10_000,
                total_mttr_minutes: 30,
                avg_mttr_minutes: 30,
                worst_mttr_minutes: 30,
            }
        );
        assert_eq!(
            outage_analytics::aggregate(&history),
            OutageAggregate {
                count: 1,
                total_mttr_minutes: 30,
                min_mttr_minutes: 30,
                max_mttr_minutes: 30,
                over_threshold: 0,
            }
        );
        assert_eq!(outage_analytics::longest_outage(&history), Some(&history[0]));
    }

    #[test]
    fn multiple_outages_report_counts_totals_and_ordered_severity_sections() {
        let history = [
            outage("OUT_A", "low", 10, 15),
            outage("OUT_B", "critical", 40, 30),
            outage("OUT_C", "low", 20, 15),
        ];
        let summary = sla_summary::build_summary(&[
            outcome("low", true, 10),
            outcome("critical", false, 40),
            outcome("low", false, 20),
        ]);

        assert_eq!(
            summary,
            SlaSummary {
                total: 3,
                met: 1,
                violated: 2,
                compliance_bps: 3_333,
                total_mttr_minutes: 70,
                avg_mttr_minutes: 23,
                worst_mttr_minutes: 40,
            }
        );
        assert_eq!(
            outage_analytics::aggregate(&history),
            OutageAggregate {
                count: 3,
                total_mttr_minutes: 70,
                min_mttr_minutes: 10,
                max_mttr_minutes: 40,
                over_threshold: 2,
            }
        );

        let sections = outage_analytics::sections_by_severity(&history);
        assert_eq!(sections.len(), 2);
        assert_eq!(sections[0].severity, "critical");
        assert_eq!(sections[0].aggregate.count, 1);
        assert_eq!(sections[1].severity, "low");
        assert_eq!(sections[1].aggregate.count, 2);
        assert_eq!(outage_analytics::longest_outage(&history).unwrap().outage_id, "OUT_B");
    }
}
