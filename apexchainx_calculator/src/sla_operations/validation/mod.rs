//! Validation helpers for report inputs and outputs.

pub mod threshold_bounds;

pub mod aggregation_inputs;
pub mod invariants;
pub mod report_windows;

#[cfg(test)]
mod tests {
    use super::threshold_bounds::{ThresholdBounds, ThresholdBoundsError::*};
    use crate::sla_operations::primitives::{health_score_from_violation_bps, violation_bps};
    use crate::sla_operations::reporting::sla_summary::{build_summary, SlaOutcome};

    #[test]
    fn test_threshold_bounds_edges() {
        assert_eq!(ThresholdBounds::new(5, 4), Err(NonAscending));
        assert_eq!(ThresholdBounds::new(5, 5), Err(EmptySpan));
        let bounds = ThresholdBounds::new(1, u64::MAX).unwrap();
        assert!(bounds.contains(1) && bounds.contains(u64::MAX) && !bounds.contains(0));
    }

    #[test]
    fn test_reports_agree_with_primitives() {
        let outage = |met, mttr_minutes| SlaOutcome { severity: "high".into(), met, mttr_minutes };
        assert_eq!(build_summary(&[]).total, 0);
        assert_eq!(build_summary(&[outage(false, 40)]).compliance_bps, 0);
        let many = build_summary(&[outage(true, 10), outage(false, 50)]);
        assert_eq!((many.avg_mttr_minutes, many.worst_mttr_minutes), (30, 50));
        let bps = violation_bps(many.total, many.violated);
        assert_eq!(bps + many.compliance_bps, 10_000);
        assert_eq!(health_score_from_violation_bps(bps), 50);
    }
}
