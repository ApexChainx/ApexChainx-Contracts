//! Small deterministic SLA primitives and composition helpers.

/// Clamp a rate/percentage to 0..=100.
pub fn clamp_pct(value: u32) -> u32 {
    if value > 100 { 100 } else { value }
}

/// Compute violation rate in basis points from counters.
pub fn violation_bps(total: u32, violations: u32) -> u32 {
    if total == 0 || violations == 0 {
        return 0;
    }
    let v = if violations > total { total } else { violations };
    ((v as u64 * 10_000u64) / total as u64) as u32
}

/// Compose a simple health score (0..=100) from violation bps.
/// 0 bps => 100, 10_000 bps => 0.
pub fn health_score_from_violation_bps(violation_bps: u32) -> u32 {
    let bps = if violation_bps > 10_000 { 10_000 } else { violation_bps };
    100u32.saturating_sub((bps / 100) as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_primitives_basic_boundaries() {
        assert_eq!(clamp_pct(0), 0);
        assert_eq!(clamp_pct(100), 100);
        assert_eq!(clamp_pct(101), 100);
        assert_eq!(violation_bps(0, 0), 0);
        assert_eq!(violation_bps(10, 0), 0);
    }

    #[test]
    fn test_primitives_compose_deterministically() {
        let bps = violation_bps(200, 50); // 2500 bps
        let score = health_score_from_violation_bps(bps);
        assert_eq!(bps, 2500);
        assert_eq!(score, 75);
        // same inputs => same outputs
        assert_eq!(health_score_from_violation_bps(violation_bps(200, 50)), 75);
    }

    #[test]
    fn test_primitives_handle_invalid_or_extreme_inputs() {
        assert_eq!(violation_bps(10, 20), 10_000); // capped to total
        assert_eq!(health_score_from_violation_bps(20_000), 0);
        assert_eq!(health_score_from_violation_bps(1), 100); // integer bps/100 floor
    }
}
