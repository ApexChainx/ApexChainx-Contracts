#[cfg(test)]
mod severity_curve_tests {
    // #610 – Boundary fixtures for the severity curves documented in
    // docs/SEVERITY_CURVES.md. Every edge of the admissible configuration
    // region is pinned as an accept/reject pair so the region cannot drift
    // away from the documentation.
    #![allow(clippy::module_inception)]
    use crate::{SLACalculatorContract, SLACalculatorContractClient};
    use soroban_sdk::{symbol_short, testutils::Address as _, Address, Env, Symbol};

    fn setup(env: &Env) -> (Address, Address, SLACalculatorContractClient<'_>) {
        env.mock_all_auths();
        let contract_id = env.register_contract(None, SLACalculatorContract);
        let client = SLACalculatorContractClient::new(env, &contract_id);
        let admin = Address::generate(env);
        let operator = Address::generate(env);
        client.initialize(&admin, &operator);
        (admin, operator, client)
    }

    /// Baseline config that satisfies every rule, used to bring storage into
    /// a state against which the cross-severity validators can be exercised.
    ///
    /// Writes run bottom-up (low → medium → high → critical) so every write
    /// already satisfies the adjacent-pair ordering checks (#487): raising a
    /// tier before its less-severe neighbour would otherwise be rejected.
    fn seed_baseline(client: &SLACalculatorContractClient<'_>, admin: &Address) {
        client.set_config(admin, &symbol_short!("low"), &1440, &10, &500);
        client.set_config(admin, &symbol_short!("medium"), &240, &10, &500);
        client.set_config(admin, &symbol_short!("high"), &120, &50, &500);
        client.set_config(admin, &symbol_short!("critical"), &60, &50, &500);
    }

    fn accepts(
        client: &SLACalculatorContractClient<'_>,
        admin: &Address,
        sev: Symbol,
        t: u32,
        p: i128,
        r: i128,
    ) {
        assert_eq!(
            client.try_set_config(admin, &sev, &t, &p, &r).map(|_| ()),
            Ok(()),
            "expected accept for boundary ({:?}_{}_{}_{})",
            alloc::string::ToString::to_string(&sev),
            t,
            p,
            r
        );
    }

    fn rejects(
        client: &SLACalculatorContractClient<'_>,
        admin: &Address,
        sev: Symbol,
        t: u32,
        p: i128,
        r: i128,
    ) {
        assert!(
            client.try_set_config(admin, &sev, &t, &p, &r).is_err(),
            "expected reject for boundary ({:?}_{}_{}_{})",
            alloc::string::ToString::to_string(&sev),
            t,
            p,
            r
        );
    }

    // ── General bounds (1..=1440, 1..=10000, 1..=100000) ─────────────
    //
    // The shared-range min/max are enforced by validate_general_bounds
    // (exercised directly in test_documented_edges_direct). Through set_config
    // only the window intersecting the per-severity region is reachable, which
    // is what these client-level cases pin.

    #[test]
    fn test_general_bounds_threshold_via_client() {
        let env = Env::default();
        let (admin, _, client) = setup(&env);
        // The general minimum (1) is reachable through set_config on the most
        // severe tier: critical has no next-higher severity, so 1 only has to
        // stay within its per-severity cap (≤ 60). Penalty must satisfy the
        // critical floor (≥ 50). Using `low` here would violate the required
        // critical ≤ high ≤ medium ≤ low ordering against the seeded defaults.
        accepts(&client, &admin, symbol_short!("critical"), 1, 50, 100);
        rejects(&client, &admin, symbol_short!("critical"), 0, 50, 100);
    }

    #[test]
    fn test_general_bounds_penalty_via_client() {
        let env = Env::default();
        let (admin, _, client) = setup(&env);
        accepts(&client, &admin, symbol_short!("low"), 60, 1, 100);
        rejects(&client, &admin, symbol_short!("low"), 60, 0, 100);
    }

    #[test]
    fn test_general_bounds_reward_via_client() {
        let env = Env::default();
        let (admin, _, client) = setup(&env);
        accepts(&client, &admin, symbol_short!("medium"), 60, 25, 100);
        rejects(&client, &admin, symbol_short!("medium"), 60, 25, 0);
    }

    // ── Per-severity caps/floors ─────────────────────────────────────

    #[test]
    fn test_threshold_caps() {
        let env = Env::default();
        let (admin, _, client) = setup(&env);
        // Establish a ladder that admits each tier at its cap: low 1440,
        // medium 240, high 120, then critical 60.
        client.set_config(&admin, &symbol_short!("low"), &1440, &10, &500);
        client.set_config(&admin, &symbol_short!("medium"), &240, &10, &500);
        client.set_config(&admin, &symbol_short!("high"), &120, &25, &500);
        accepts(&client, &admin, symbol_short!("critical"), 60, 50, 500);
        rejects(&client, &admin, symbol_short!("critical"), 61, 50, 500);
        accepts(&client, &admin, symbol_short!("high"), 120, 25, 500);
        rejects(&client, &admin, symbol_short!("high"), 121, 25, 500);
        accepts(&client, &admin, symbol_short!("medium"), 240, 10, 500);
        rejects(&client, &admin, symbol_short!("medium"), 241, 10, 500);
    }

    #[test]
    fn test_penalty_floors() {
        let env = Env::default();
        let (admin, _, client) = setup(&env);
        // Establish the same bottom-up ladder as `test_threshold_caps` so each
        // tier can be exercised at its penalty floor.
        client.set_config(&admin, &symbol_short!("low"), &1440, &10, &500);
        client.set_config(&admin, &symbol_short!("medium"), &240, &10, &500);
        client.set_config(&admin, &symbol_short!("high"), &120, &25, &500);
        accepts(&client, &admin, symbol_short!("critical"), 60, 50, 500);
        rejects(&client, &admin, symbol_short!("critical"), 60, 49, 500);
        accepts(&client, &admin, symbol_short!("high"), 120, 25, 500);
        rejects(&client, &admin, symbol_short!("high"), 120, 24, 500);
        accepts(&client, &admin, symbol_short!("medium"), 240, 10, 500);
        rejects(&client, &admin, symbol_short!("medium"), 240, 9, 500);
    }

    #[test]
    fn test_low_cap_and_exemption() {
        let env = Env::default();
        let (admin, _, client) = setup(&env);
        // low penalty cap = 100; threshold capped only by the general 1440.
        accepts(&client, &admin, symbol_short!("low"), 1440, 100, 500);
        rejects(&client, &admin, symbol_short!("low"), 1440, 101, 500);
        accepts(&client, &admin, symbol_short!("low"), 1440, 1, 500);
        // low is exempt from the cross-severity upper check: any value within
        // its own cap is accepted even if it exceeds medium's penalty.
    }

    // ── Cross-parameter reward ratio (penalty * 3 < reward * 2) ─────

    #[test]
    fn test_reward_ratio_boundary() {
        let env = Env::default();
        let (admin, _, client) = setup(&env);
        // Raise the ladder (low 1440, medium 240, high 120) so a medium penalty
        // of 60 sits within the cross-severity ordering (high ≥ medium ≥ low).
        client.set_config(&admin, &symbol_short!("low"), &1440, &10, &500);
        client.set_config(&admin, &symbol_short!("medium"), &240, &25, &500);
        client.set_config(&admin, &symbol_short!("high"), &120, &60, &500);
        // Rule (docs/SEVERITY_CURVES.md): reject when penalty * 3 >= reward * 2.
        // For penalty 60: 3 * 60 = 180, so reward 90 gives 180 >= 180 → reject
        // and reward 91 gives 180 >= 182 false → accept.
        accepts(&client, &admin, symbol_short!("medium"), 240, 60, 91);
        rejects(&client, &admin, symbol_short!("medium"), 240, 60, 90);
    }

    #[test]
    fn test_mttr_just_below_at_and_above_each_severity_threshold() {
        let env = Env::default();
        let (admin, _, client) = setup(&env);
        seed_baseline(&client, &admin);

        for (severity, threshold) in [
            (symbol_short!("critical"), 60u32),
            (symbol_short!("high"), 120u32),
            (symbol_short!("medium"), 240u32),
            (symbol_short!("low"), 1440u32),
        ] {
            let just_below = client.calculate_sla_view(
                &symbol_short!("curve"),
                &severity,
                &(threshold - 1),
            );
            let at_threshold =
                client.calculate_sla_view(&symbol_short!("curve"), &severity, &threshold);
            let just_above = client.calculate_sla_view(
                &symbol_short!("curve"),
                &severity,
                &(threshold + 1),
            );

            assert_eq!(just_below.status, symbol_short!("met"));
            assert_eq!(at_threshold.status, symbol_short!("met"));
            assert_eq!(just_above.status, symbol_short!("viol"));
            assert_eq!(just_below.mttr_minutes, threshold - 1);
            assert_eq!(at_threshold.mttr_minutes, threshold);
            assert_eq!(just_above.mttr_minutes, threshold + 1);
            assert!(just_above.amount < 0);
        }
    }

    // ── Cross-severity ordering (critical ≥ high ≥ medium; low exempt) ─

    #[test]
    fn test_cross_severity_threshold_ordering() {
        let env = Env::default();
        let (admin, _, client) = setup(&env);
        seed_baseline(&client, &admin); // crit 60, high 120, medium 240, low 1440
                                        // In-order edges.
        accepts(&client, &admin, symbol_short!("high"), 120, 25, 500);
        accepts(&client, &admin, symbol_short!("medium"), 240, 10, 500);
        accepts(&client, &admin, symbol_short!("low"), 1440, 10, 500);
        // Inversions against adjacent stored severities are rejected.
        rejects(&client, &admin, symbol_short!("high"), 59, 25, 500); // < critical 60
        rejects(&client, &admin, symbol_short!("medium"), 119, 10, 500); // < high 120
        rejects(&client, &admin, symbol_short!("low"), 239, 10, 500); // < medium 240
    }

    #[test]
    fn test_cross_severity_penalty_ordering() {
        let env = Env::default();
        let (admin, _, client) = setup(&env);
        seed_baseline(&client, &admin); // crit 50, high 50, medium 10, low 10
                                        // In-order edges.
        accepts(&client, &admin, symbol_short!("critical"), 60, 50, 500);
        accepts(&client, &admin, symbol_short!("medium"), 240, 50, 500);
        accepts(&client, &admin, symbol_short!("high"), 120, 50, 500);
        // Inversions are rejected.
        rejects(&client, &admin, symbol_short!("medium"), 240, 51, 500); // > high 50
        rejects(&client, &admin, symbol_short!("high"), 120, 51, 500); // > critical 50
                                                                       // Low exemption: 60 exceeds medium (50) yet is within the low cap 100.
        accepts(&client, &admin, symbol_short!("low"), 1440, 60, 500);
        // Critical must never drop below high.
        rejects(&client, &admin, symbol_short!("critical"), 60, 49, 500);
    }

    // ── Direct validator pinning (edges, incl. the shared-range cap that
    //    canonical severities cannot reach through set_config) ─────────

    #[test]
    fn test_documented_edges_direct() {
        assert!(SLACalculatorContract::validate_config(&symbol_short!("critical"), 60, 50, 500).is_ok());
        assert!(SLACalculatorContract::validate_config(&symbol_short!("critical"), 61, 50, 500).is_err());
        assert!(SLACalculatorContract::validate_config(&symbol_short!("high"), 120, 25, 500).is_ok());
        assert!(SLACalculatorContract::validate_config(&symbol_short!("high"), 121, 25, 500).is_err());
        assert!(SLACalculatorContract::validate_config(&symbol_short!("medium"), 240, 10, 500).is_ok());
        assert!(SLACalculatorContract::validate_config(&symbol_short!("medium"), 241, 10, 500).is_err());
        assert!(SLACalculatorContract::validate_config(&symbol_short!("low"), 1440, 100, 500).is_ok());
        assert!(SLACalculatorContract::validate_config(&symbol_short!("low"), 1440, 101, 500).is_err());

        assert!(SLACalculatorContract::validate_general_bounds(0, 1, 100).is_err());
        assert!(SLACalculatorContract::validate_general_bounds(1441, 1, 100).is_err());
        assert!(SLACalculatorContract::validate_general_bounds(1, 0, 100).is_err());
        assert!(SLACalculatorContract::validate_general_bounds(1, 10001, 100).is_err());
        assert!(SLACalculatorContract::validate_general_bounds(1, 1, 0).is_err());
        assert!(SLACalculatorContract::validate_general_bounds(1, 1, 100_001).is_err());
        assert!(SLACalculatorContract::validate_general_bounds(1, 1, 100_000).is_ok());
    }

    #[test]
    fn test_mttr_edges_and_threshold_relationships() {
        let env = Env::default();
        let (admin, operator, client) = setup(&env);
        // Default critical threshold is 15 minutes, inclusive.
        for (id, mttr, want) in [("M14", 14, "met"), ("M15", 15, "met"), ("M16", 16, "viol")] {
            let r = client.calculate_sla(&operator, &Symbol::new(&env, id), &symbol_short!("critical"), &mttr);
            assert_eq!(r.status, Symbol::new(&env, want));
        }
        rejects(&client, &admin, symbol_short!("medium"), 121, 25, 750); // > low 120
        assert!(SLACalculatorContract::validate_general_bounds(u32::MAX, 1, 100).is_err());
    }

    #[test]
    fn test_failed_cross_contract_calls_leave_nothing_to_undo() {
        use crate::cross_contract_safety::*;
        let env = Env::default();
        let (target, mut safety) = (Address::generate(&env), CrossContractSafety::new(&env));
        let mut call = |undo| safety.call(&env, &target, &FN_LOCK_FUNDS, &[], undo, soroban_sdk::Vec::new(&env));
        // A compensation equal to the original call would repeat it, not undo it.
        assert!(call(FN_LOCK_FUNDS).is_err());
        // Unknown contract: the failure propagates and demands a rollback.
        assert!(requires_rollback(call(COMP_UNLOCK_FUNDS).unwrap_err().status));
        assert!(!safety.has_pending());
    }
}
