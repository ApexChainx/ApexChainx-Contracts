//! Validation helpers for metric payloads.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MetricValidationError {
    ViolationsExceedTotal,
    NegativeReward,
    PositivePenalty,
}

/// Validate aggregate metric payload values.
pub fn validate_metric_totals(
    total: u32,
    violations: u32,
    rewards: i128,
    penalties: i128,
) -> Result<(), MetricValidationError> {
    if violations > total {
        return Err(MetricValidationError::ViolationsExceedTotal);
    }
    if rewards < 0 {
        return Err(MetricValidationError::NegativeReward);
    }
    if penalties > 0 {
        return Err(MetricValidationError::PositivePenalty);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_validate_metric_totals_accepts_valid_payload() {
        assert_eq!(validate_metric_totals(10, 3, 100, -20), Ok(()));
        assert_eq!(validate_metric_totals(0, 0, 0, 0), Ok(()));
    }

    #[test]
    fn test_validate_metric_totals_rejects_invalid_states() {
        assert_eq!(
            validate_metric_totals(2, 3, 0, 0),
            Err(MetricValidationError::ViolationsExceedTotal)
        );
        assert_eq!(
            validate_metric_totals(2, 1, -1, 0),
            Err(MetricValidationError::NegativeReward)
        );
        assert_eq!(
            validate_metric_totals(2, 1, 0, 1),
            Err(MetricValidationError::PositivePenalty)
        );
    }

    #[test]
    fn test_validate_metric_totals_rejects_boundary_violation() {
        assert_eq!(validate_metric_totals(u32::MAX, 0, i128::MAX, i128::MIN), Ok(()));
        assert_eq!(
            validate_metric_totals(0, 1, 0, 0),
            Err(MetricValidationError::ViolationsExceedTotal)
        );
    }

    #[test]
    fn test_validate_metric_totals_reports_first_error() {
        use MetricValidationError::*;
        assert_eq!(validate_metric_totals(1, 2, -1, 1), Err(ViolationsExceedTotal));
        assert_eq!(validate_metric_totals(2, 2, -1, 1), Err(NegativeReward));
    }
}
