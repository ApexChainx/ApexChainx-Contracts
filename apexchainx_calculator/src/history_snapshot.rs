//! Deterministic history snapshot helpers.
//!
//! Provides a read-only snapshot view over retained SLA history entries.
//! This module is additive and does not mutate storage.

use soroban_sdk::{Env, Vec};

use crate::{history, SLAResult};

/// Snapshot of retained history entries in oldest-to-newest order.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HistorySnapshot {
    pub entries: Vec<SLAResult>,
}

/// Build a snapshot of all retained history entries.
pub fn snapshot_history(env: &Env) -> HistorySnapshot {
    HistorySnapshot {
        entries: history::read_all_entries(env),
    }
}

/// Return snapshot entries filtered to a specific outage id, preserving order.
pub fn snapshot_for_outage(env: &Env, outage_id: &soroban_sdk::Symbol) -> HistorySnapshot {
    HistorySnapshot {
        entries: history::entries_for_outage(env, outage_id),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SLACalculatorContract, SLACalculatorContractClient};
    use soroban_sdk::{symbol_short, testutils::Address as _, Address, Env};

    fn setup() -> (Env, SLACalculatorContractClient<'static>, Address) {
        let env = Env::default();
        env.mock_all_auths();
        let id = env.register_contract(None, SLACalculatorContract);
        let client = SLACalculatorContractClient::new(&env, &id);
        let admin = Address::generate(&env);
        let operator = Address::generate(&env);
        client.initialize(&admin, &operator);
        (env, client, operator)
    }

    #[test]
    fn test_history_snapshot_is_deterministic() {
        let (env, client, operator) = setup();
        client.calculate_sla(&operator, &symbol_short!("O1"), &symbol_short!("high"), &10);
        client.calculate_sla(&operator, &symbol_short!("O2"), &symbol_short!("critical"), &20);
        let a = env.as_contract(&client.address, || snapshot_history(&env));
        let b = env.as_contract(&client.address, || snapshot_history(&env));
        assert_eq!(a, b);
        assert_eq!(a.entries.len(), 2);
        assert_eq!(a.entries.get(0).unwrap().outage_id, symbol_short!("O1"));
        assert_eq!(a.entries.get(1).unwrap().outage_id, symbol_short!("O2"));
    }

    #[test]
    fn test_history_snapshot_filters_by_outage() {
        let (env, client, operator) = setup();
        client.calculate_sla(&operator, &symbol_short!("O1"), &symbol_short!("high"), &10);
        client.calculate_sla(&operator, &symbol_short!("O2"), &symbol_short!("critical"), &20);
        client.calculate_sla(&operator, &symbol_short!("O1"), &symbol_short!("high"), &40);
        let snap = env.as_contract(&client.address, || snapshot_for_outage(&env, &symbol_short!("O1")));
        assert_eq!(snap.entries.len(), 2);
        assert_eq!(snap.entries.get(0).unwrap().mttr_minutes, 10);
        assert_eq!(snap.entries.get(1).unwrap().mttr_minutes, 40);
    }

    #[test]
    fn test_history_snapshot_empty_when_no_history() {
        let (env, client, _operator) = setup();
        let snap = env.as_contract(&client.address, || snapshot_history(&env));
        assert_eq!(snap.entries.len(), 0);
    }

    #[test]
    fn test_snapshot_keeps_newest_entries_in_order_after_prune() {
        let (env, client, operator) = setup();
        for id in [symbol_short!("O1"), symbol_short!("O2"), symbol_short!("O3")] {
            client.calculate_sla(&operator, &id, &symbol_short!("high"), &10);
        }
        client.prune_history(&client.get_admin(), &2);
        let snap = env.as_contract(&client.address, || snapshot_history(&env));
        assert_eq!(snap.entries.len(), 2);
        assert_eq!(snap.entries.get(0).unwrap().outage_id, symbol_short!("O2"));
    }

    #[test]
    fn test_correlation_schema_and_admin_handoff() {
        use crate::{event_correlation::generate_correlation_id, event_schema::EVENT_SCHEMAS, SLAError};
        let (env, client, _) = setup();
        let id = |name| generate_correlation_id(&env, &soroban_sdk::Symbol::new(&env, name), 7);
        assert_ne!(id("OUT_A"), id("OUT_a"));
        assert_eq!(EVENT_SCHEMAS.len(), 28);
        assert!(EVENT_SCHEMAS.iter().all(|e| soroban_sdk::Symbol::new(&env, e.0) == e.1));
        // Replacing a proposal revokes the first nominee; cancelling revokes both.
        let (admin, a, b) = (client.get_admin(), Address::generate(&env), Address::generate(&env));
        client.propose_admin(&admin, &a);
        client.propose_admin(&admin, &b);
        assert_eq!(client.try_accept_admin(&a), Err(Ok(SLAError::Unauthorized)));
        client.cancel_admin_proposal(&admin);
        assert_eq!(client.try_accept_admin(&b), Err(Ok(SLAError::NoPendingTransfer)));
    }
}
