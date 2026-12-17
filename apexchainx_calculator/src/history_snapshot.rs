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
}
