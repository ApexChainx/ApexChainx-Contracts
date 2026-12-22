//! Validation helpers for report inputs and outputs.
//!
//! The sub-modules historically repeated three small checks: an inclusive
//! numeric range (thresholds, MTTR bounds, report windows), a non-empty text
//! input (identifiers, severity names), and the "whole" basis-point value.
//! Those checks now live here once, and each sub-module maps the shared error
//! onto its own public error type. Public APIs and error variants are
//! unchanged; only the implementation is shared.
//!
//! # Invariants
//!
//! - An inclusive range is valid only when `lower < upper`. Equal bounds are
//!   empty; inverted bounds are rejected before the empty check.
//! - A text input is non-empty when it contains at least one byte.
//! - 100% is exactly [`BPS_WHOLE`] basis points.

pub mod aggregation_inputs;
pub mod identifiers;
pub mod invariants;
pub mod mttr_input;
pub mod report_windows;
pub mod severity_names;
pub mod threshold_bounds;

/// 100% expressed in basis points.
pub const BPS_WHOLE: u32 = 10_000;

/// Why an inclusive range was rejected by [`validate_inclusive_range`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RangeBoundsError {
    /// `lower > upper`.
    Inverted,
    /// `lower == upper` (the range has no members).
    Empty,
}

/// Validates an inclusive `lower..=upper` range.
///
/// Shared by threshold bounds, MTTR bounds and report windows so the three
/// callers cannot drift apart on ordering or empty-range semantics.
#[must_use]
pub const fn validate_inclusive_range(lower: u64, upper: u64) -> Result<(), RangeBoundsError> {
    if lower > upper {
        Err(RangeBoundsError::Inverted)
    } else if lower == upper {
        Err(RangeBoundsError::Empty)
    } else {
        Ok(())
    }
}

/// Why a text input was rejected by [`require_non_empty`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EmptyInputError {
    /// The input contains no bytes.
    Empty,
}

/// Shared non-empty check for identifiers and severity names.
#[must_use]
pub const fn require_non_empty(value: &str) -> Result<(), EmptyInputError> {
    if value.as_bytes().is_empty() {
        Err(EmptyInputError::Empty)
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_shared_range_matches_each_public_mapping() {
        assert_eq!(validate_inclusive_range(5, 4), Err(RangeBoundsError::Inverted));
        assert_eq!(validate_inclusive_range(5, 5), Err(RangeBoundsError::Empty));
        assert_eq!(validate_inclusive_range(1, 2), Ok(()));

        // Every wrapper keeps its historical error variant.
        assert_eq!(
            threshold_bounds::validate_threshold_bounds(5, 4),
            Err(threshold_bounds::ThresholdBoundsError::NonAscending)
        );
        assert_eq!(
            threshold_bounds::validate_threshold_bounds(5, 5),
            Err(threshold_bounds::ThresholdBoundsError::EmptySpan)
        );
        assert_eq!(
            mttr_input::MttrInputBounds::new(5, 4),
            Err(mttr_input::MttrInputError::InvertedRange)
        );
        assert_eq!(
            report_windows::validate_window(5, 4),
            Err(report_windows::WindowError::InvertedRange)
        );
        assert_eq!(
            report_windows::validate_window(5, 5),
            Err(report_windows::WindowError::EmptyRange)
        );
    }

    #[test]
    fn test_shared_non_empty_matches_identifier_and_severity_errors() {
        assert_eq!(require_non_empty(""), Err(EmptyInputError::Empty));
        assert_eq!(require_non_empty("x"), Ok(()));
        assert_eq!(
            identifiers::validate_identifier("", 8),
            Err(identifiers::IdentifierError::Empty)
        );
        assert_eq!(
            severity_names::validate_severity_name(""),
            Err(severity_names::SeverityNameError::Empty)
        );
    }

    #[test]
    fn test_bps_whole_is_shared_by_invariant_checks() {
        assert_eq!(BPS_WHOLE, 10_000);
        assert_eq!(invariants::check_bps(10_000), Ok(()));
        assert_eq!(
            invariants::check_bps(10_001),
            Err(invariants::InvariantError::BpsOutOfRange)
        );
        assert_eq!(invariants::check_shares_within_whole(&[5_000, 5_000]), Ok(()));
        assert_eq!(
            invariants::check_shares_within_whole(&[6_000, 5_000]),
            Err(invariants::InvariantError::SharesExceedWhole)
        );
    }

    #[test]
    fn test_existing_validation_contract_is_preserved() {
        let record = aggregation_inputs::AggregationRecord {
            outage_id: "out-1",
            severity: "high",
            mttr_minutes: 10,
            threshold_minutes: 30,
        };
        assert_eq!(aggregation_inputs::validate_records(&[record]), Ok(()));
        assert_eq!(aggregation_inputs::validate_counters(3, 2), Ok(()));
        assert_eq!(mttr_input::validate_mttr_range(5, 1, 10), Ok(()));
        assert_eq!(severity_names::normalize_severity_name("CRIT"), Some("critical"));
    }
}
