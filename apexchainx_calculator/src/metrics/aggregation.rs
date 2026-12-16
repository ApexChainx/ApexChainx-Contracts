//! Deterministic metric aggregation helpers.

/// Aggregate a slice of u64 values into (count, sum, min, max).
/// Empty input returns (0,0,0,0).
pub fn rollup_u64(values: &[u64]) -> (u32, u64, u64, u64) {
    if values.is_empty() {
        return (0, 0, 0, 0);
    }
    let mut sum: u64 = 0;
    let mut min = u64::MAX;
    let mut max = 0u64;
    let mut count: u32 = 0;
    for v in values.iter().copied() {
        sum = sum.saturating_add(v);
        if v < min { min = v; }
        if v > max { max = v; }
        count = count.saturating_add(1);
    }
    (count, sum, min, max)
}

#[cfg(test)]
mod tests {
    use super::rollup_u64;

    #[test]
    fn test_rollup_empty_window() {
        assert_eq!(rollup_u64(&[]), (0, 0, 0, 0));
    }

    #[test]
    fn test_rollup_math_and_boundaries() {
        assert_eq!(rollup_u64(&[5]), (1, 5, 5, 5));
        assert_eq!(rollup_u64(&[2, 10, 4]), (3, 16, 2, 10));
    }

    #[test]
    fn test_rollup_saturates_on_sum() {
        let (count, sum, min, max) = rollup_u64(&[u64::MAX, 1]);
        assert_eq!(count, 2);
        assert_eq!(sum, u64::MAX);
        assert_eq!(min, 1);
        assert_eq!(max, u64::MAX);
    }
}
