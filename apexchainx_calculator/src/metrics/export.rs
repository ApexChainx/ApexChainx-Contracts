//! Deterministic metric export formatting helpers.

/// Render metrics as a stable CSV string with a fixed header/order.
pub fn render_metrics_csv(total: u32, violations: u32, rewards: i128, penalties: i128) -> alloc::string::String {
    let mut s = alloc::string::String::from("total,violations,rewards,penalties\n");
    use alloc::string::ToString;
    s.push_str(&total.to_string());
    s.push(',');
    s.push_str(&violations.to_string());
    s.push(',');
    s.push_str(&rewards.to_string());
    s.push(',');
    s.push_str(&penalties.to_string());
    s
}

#[cfg(test)]
mod tests {
    use super::render_metrics_csv;

    #[test]
    fn test_render_metrics_csv_has_stable_header_and_order() {
        let out = render_metrics_csv(10, 2, 500, -100);
        assert_eq!(out, "total,violations,rewards,penalties\n10,2,500,-100");
    }

    #[test]
    fn test_render_metrics_csv_handles_zero_and_negative() {
        let out = render_metrics_csv(0, 0, 0, -1);
        assert_eq!(out, "total,violations,rewards,penalties\n0,0,0,-1");
    }
}
