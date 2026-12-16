//! Retention window decision helpers.

/// Returns true when a record with `age_secs` should be retained given `window_secs`.
/// Boundary rule: records exactly at the window edge are retained.
pub fn should_retain(age_secs: u64, window_secs: u64) -> bool {
    age_secs <= window_secs
}

/// Returns how many items from the front (oldest-first) should be dropped
/// to satisfy `max_entries`. Saturates safely for small inputs.
pub fn drop_count_for_limit(total_entries: u32, max_entries: u32) -> u32 {
    total_entries.saturating_sub(max_entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_retention_cutoff_boundaries() {
        assert!(should_retain(0, 100));
        assert!(should_retain(99, 100));
        assert!(should_retain(100, 100)); // edge kept
        assert!(!should_retain(101, 100));
    }

    #[test]
    fn test_drop_count_for_limit() {
        assert_eq!(drop_count_for_limit(0, 10), 0);
        assert_eq!(drop_count_for_limit(10, 10), 0);
        assert_eq!(drop_count_for_limit(11, 10), 1);
        assert_eq!(drop_count_for_limit(500, 100), 400);
    }
}
