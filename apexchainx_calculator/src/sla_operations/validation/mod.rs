//! Validation helpers for report inputs and outputs.

pub mod threshold_bounds;

pub mod aggregation_inputs;
pub mod invariants;
pub mod report_windows;


#[cfg(test)]
mod workspace_validation_tests {
    use super::aggregation_inputs::{validate_counters, validate_records, AggregationRecord, InputError};
    use super::invariants::{check_bps, check_net, InvariantError};

    #[test]
    fn test_validation_rejects_invalid_severity_config_combinations_and_counts() {
        let records = [AggregationRecord { outage_id: "O1", severity: "", mttr_minutes: 1, threshold_minutes: 10 }];
        assert_eq!(validate_records(&records), Err(InputError::EmptySeverity));
        assert_eq!(validate_counters(1, 2), Err(InputError::ViolationsExceedTotal));
    }

    #[test]
    fn test_validation_boundary_values() {
        let ok = [AggregationRecord { outage_id: "O1", severity: "high", mttr_minutes: 0, threshold_minutes: 1 }];
        assert_eq!(validate_records(&ok), Ok(()));
        assert_eq!(check_bps(10_000), Ok(()));
        assert_eq!(check_bps(10_001), Err(InvariantError::BpsOutOfRange));
        assert_eq!(check_net(0, 0, 0), Ok(()));
    }
}
