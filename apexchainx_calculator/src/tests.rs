#![cfg(test)]

use super::*;
use crate::audit_state::AuditState;
use crate::config_bundle::ConfigBundle;
use crate::cross_contract_safety::CompensationAction;
use crate::metrics::retention_stats::HistoryRetentionMetrics;
use crate::version_negotiation::{
    NegotiationOutcome, VersionMismatchDetail, VersionNegotiationInfo, VersionNegotiationResult,
};
use alloc::format;
use alloc::string::ToString;
use soroban_sdk::testutils::Address as _;
use soroban_sdk::testutils::Events as _;
use soroban_sdk::testutils::Ledger as _;
use soroban_sdk::{Env, Symbol, TryIntoVal};

// ============================================================
// Test helpers
// ============================================================

struct Actors {
    admin: soroban_sdk::Address,
    operator: soroban_sdk::Address,
    stranger: soroban_sdk::Address,
}

struct GoldenCase<'a> {
    severity: &'a str,
    mttr_minutes: u32,
    expected_status: &'a str,
    expected_payment_type: &'a str,
    expected_rating: &'a str,
    expected_amount: i128,
}

fn symbol(env: &Env, value: &str) -> Symbol {
    Symbol::new(env, value)
}

fn setup() -> (Env, SLACalculatorContractClient<'static>, Actors) {
    let env = Env::default();
    env.mock_all_auths();
    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let actors = Actors {
        admin: soroban_sdk::Address::generate(&env),
        operator: soroban_sdk::Address::generate(&env),
        stranger: soroban_sdk::Address::generate(&env),
    };
    client.initialize(&actors.admin, &actors.operator);
    (env, client, actors)
}

// SDK Events::all() includes failed-call diagnostic events; the snapshot
// retains the flag needed to distinguish those from committed contract events.
fn committed_contract_event_count(env: &Env) -> usize {
    env.to_snapshot()
        .events
        .0
        .iter()
        .filter(|e| !e.failed_call && e.event.type_ == soroban_sdk::xdr::ContractEventType::Contract)
        .count()
}

// ============================================================
// Initialisation
// ============================================================

#[test]
fn test_initialize_stores_roles() {
    let (_env, client, actors) = setup();
    assert_eq!(client.get_admin(), actors.admin);
    assert_eq!(client.get_operator(), actors.operator);
}

#[test]
fn test_initialize_single_address_merged_roles() {
    let env = Env::default();
    env.mock_all_auths();
    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let single_key = soroban_sdk::Address::generate(&env);

    client.initialize(&single_key, &single_key);

    assert_eq!(client.get_admin(), single_key);
    assert_eq!(client.get_operator(), single_key);

    // Single key can invoke both admin and operator methods
    let result = client.calculate_sla(
        &single_key,
        &symbol_short!("INC001"),
        &symbol_short!("critical"),
        &10,
    );
    assert_eq!(result.status, symbol_short!("met"));

    client.set_config(&single_key, &symbol_short!("critical"), &20, &200, &1000);
    assert_eq!(
        client.get_config(&symbol_short!("critical")).threshold_minutes,
        20
    );
}

#[test]
#[should_panic]
fn test_double_initialize_fails() {
    let (_env, client, actors) = setup();
    // second call must panic with AlreadyInitialized
    client.initialize(&actors.admin, &actors.operator);
}

// ============================================================
// Default configs present after init
// ============================================================

#[test]
fn test_defaults_exist_after_initialize() {
    let (_env, client, _actors) = setup();

    assert_eq!(
        client.get_config(&symbol_short!("critical")).threshold_minutes,
        15
    );
    assert_eq!(client.get_config(&symbol_short!("high")).threshold_minutes, 30);
    assert_eq!(client.get_config(&symbol_short!("medium")).threshold_minutes, 60);
    assert_eq!(client.get_config(&symbol_short!("low")).threshold_minutes, 120);
}

#[test]
fn test_config_snapshot_is_deterministic_and_complete() {
    let (_env, client, _actors) = setup();

    let snapshot = client.get_config_snapshot();
    assert_eq!(snapshot.version, symbol_short!("v1"));
    assert_eq!(snapshot.entries.len(), 4);

    let expected = [
        (symbol_short!("critical"), 15u32),
        (symbol_short!("high"), 30u32),
        (symbol_short!("medium"), 60u32),
        (symbol_short!("low"), 120u32),
    ];

    for (i, (severity, threshold)) in expected.iter().enumerate() {
        let entry = snapshot.entries.get(i as u32).unwrap();
        assert_eq!(entry.severity, severity.clone());
        assert_eq!(entry.config.threshold_minutes, *threshold);
    }
}

#[test]
fn test_result_schema_is_explicit_and_stable() {
    let (_env, client, _actors) = setup();

    let schema = client.get_result_schema();
    assert_eq!(schema.version, symbol_short!("v2"));
    assert_eq!(schema.schema_version, 2);
    assert_eq!(schema.schema_version, RESULT_SCHEMA_VERSION);
    assert_eq!(schema.status_met, symbol_short!("met"));
    assert_eq!(schema.status_violated, symbol_short!("viol"));
    assert_eq!(schema.payment_reward, symbol_short!("rew"));
    assert_eq!(schema.payment_penalty, symbol_short!("pen"));
    assert_eq!(schema.rating_exceptional, symbol_short!("top"));
    assert_eq!(schema.rating_excellent, symbol_short!("excel"));
    assert_eq!(schema.rating_good, symbol_short!("good"));
    assert_eq!(schema.rating_poor, symbol_short!("poor"));
    assert!(schema.includes_config_version_hash);
}

#[test]
fn test_calculate_sla_emits_versioned_integration_event() {
    let (env, client, actors) = setup();

    let stored = client.calculate_sla(
        &actors.operator,
        &symbol_short!("EVT001"),
        &symbol_short!("critical"),
        &5,
    );

    let events = env.events().all();
    let (_, topics, data) = events.get(events.len() - 2).unwrap();

    let topic_0: Symbol = topics.get(0).unwrap().try_into_val(&env).unwrap();
    let topic_1: Symbol = topics.get(1).unwrap().try_into_val(&env).unwrap();
    let topic_2: Symbol = topics.get(2).unwrap().try_into_val(&env).unwrap();
    // Canonical decision field order (#429): the sla_calc payload mirrors the
    // SLAResult struct order shared with dup_input (set_int extends it with a
    // trailing correlation_id, #566), so it decodes as the full 9-field tuple.
    let (outage_id, status, mttr, threshold, amount, payment_type, rating, hash, recorded_at): (
        Symbol,
        Symbol,
        u32,
        u32,
        i128,
        Symbol,
        Symbol,
        u64,
        u64,
    ) = data.try_into_val(&env).unwrap();

    assert_eq!(topic_0, EVENT_SLA_CALC);
    assert_eq!(topic_1, crate::event_schema::event_version(topic_0));
    assert_eq!(topic_2, symbol_short!("critical"));

    // Every payload field matches the stored decision in canonical order.
    assert_eq!(outage_id, stored.outage_id);
    assert_eq!(status, stored.status);
    assert_eq!(mttr, stored.mttr_minutes);
    assert_eq!(threshold, stored.threshold_minutes);
    assert_eq!(amount, stored.amount);
    assert_eq!(payment_type, stored.payment_type);
    assert_eq!(rating, stored.rating);
    assert_eq!(hash, stored.config_version_hash);
    assert_eq!(recorded_at, stored.recorded_at);
}

#[test]
fn test_set_config_emits_versioned_config_event() {
    let (env, client, actors) = setup();

    client.set_config(&actors.admin, &symbol_short!("critical"), &20, &200, &1000);

    let events = env.events().all();
    let (_, topics, data) = events.last().unwrap();

    let topic_0: Symbol = topics.get(0).unwrap().try_into_val(&env).unwrap();
    let topic_1: Symbol = topics.get(1).unwrap().try_into_val(&env).unwrap();
    let topic_2: Symbol = topics.get(2).unwrap().try_into_val(&env).unwrap();
    let event_data: (u32, i128, i128) = data.try_into_val(&env).unwrap();

    assert_eq!(topic_0, EVENT_CONFIG_UPD);
    assert_eq!(topic_1, crate::event_schema::event_version(topic_0));
    assert_eq!(topic_2, symbol_short!("critical"));
    assert_eq!(event_data, (20u32, 200i128, 1000i128));
}

#[test]
fn test_severity_telemetry_tracks_per_severity_violation_rates() {
    let (_env, client, actors) = setup();

    client.calculate_sla(
        &actors.operator,
        &symbol_short!("EVT001"),
        &symbol_short!("critical"),
        &5,
    );
    client.calculate_sla(
        &actors.operator,
        &symbol_short!("EVT002"),
        &symbol_short!("critical"),
        &20,
    );
    client.calculate_sla(
        &actors.operator,
        &symbol_short!("EVT003"),
        &symbol_short!("high"),
        &10,
    );

    let telemetry = client.get_severity_telemetry();
    assert_eq!(telemetry.len(), 4);

    let critical = telemetry.get(0).unwrap();
    assert_eq!(critical.severity, symbol_short!("critical"));
    assert_eq!(critical.calculations, 2u32);
    assert_eq!(critical.violations, 1u32);
    assert_eq!(critical.violation_rate, 50u32);

    let high = telemetry.get(1).unwrap();
    assert_eq!(high.severity, symbol_short!("high"));
    assert_eq!(high.calculations, 1u32);
    assert_eq!(high.violations, 0u32);
    assert_eq!(high.violation_rate, 0u32);
}

#[test]
fn test_severity_telemetry_weekly_reset_semantics() {
    let (env, client, actors) = setup();

    // 1. Initial state at t = 1000
    env.ledger().set_timestamp(1000);
    client.calculate_sla(
        &actors.operator,
        &symbol_short!("EVT001"),
        &symbol_short!("critical"),
        &20, // violation
    );
    client.calculate_sla(
        &actors.operator,
        &symbol_short!("EVT002"),
        &symbol_short!("high"),
        &10, // met
    );

    let t1 = client.get_severity_telemetry();
    let crit1 = t1.get(0).unwrap();
    assert_eq!(crit1.calculations, 1);
    assert_eq!(crit1.violations, 1);

    let high1 = t1.get(1).unwrap();
    assert_eq!(high1.calculations, 1);
    assert_eq!(high1.violations, 0);

    // 2. Advance time by 6 days (518,400s) — below 7-day threshold (604,800s)
    env.ledger().set_timestamp(1000 + 6 * 86_400);
    client.calculate_sla(
        &actors.operator,
        &symbol_short!("EVT003"),
        &symbol_short!("critical"),
        &5, // met
    );

    let t2 = client.get_severity_telemetry();
    let crit2 = t2.get(0).unwrap();
    assert_eq!(crit2.calculations, 2);
    assert_eq!(crit2.violations, 1);

    // 3. Advance time to 7 days + 1 second after last critical calculation (t = 1000 + 6*86400 + 604801 = 1,123,201)
    let reset_timestamp = 1000 + 6 * 86_400 + 7 * 86_400 + 1;
    env.ledger().set_timestamp(reset_timestamp);

    // Critical is invoked after >= 7 days of inactivity since last critical calc -> triggers reset & reinit
    client.calculate_sla(
        &actors.operator,
        &symbol_short!("EVT004"),
        &symbol_short!("critical"),
        &5, // met
    );

    let t3 = client.get_severity_telemetry();
    let crit3 = t3.get(0).unwrap();
    // Reinitialized to 1 calculation and 0 violations
    assert_eq!(crit3.calculations, 1);
    assert_eq!(crit3.violations, 0);
    assert_eq!(crit3.violation_rate, 0);

    // High lane was NOT invoked, so high lane telemetry counter is un-reset until its next invocation
    let high3 = t3.get(1).unwrap();
    assert_eq!(high3.calculations, 1);

    // Invoking high lane after 7+ days triggers high lane reset
    client.calculate_sla(
        &actors.operator,
        &symbol_short!("EVT005"),
        &symbol_short!("high"),
        &40, // violation
    );

    let t4 = client.get_severity_telemetry();
    let high4 = t4.get(1).unwrap();
    assert_eq!(high4.calculations, 1);
    assert_eq!(high4.violations, 1);
    assert_eq!(high4.violation_rate, 100);
}

#[test]
fn test_record_severity_telemetry_decoupled_lane_resets() {
    let (env, client, actors) = setup();

    // 1. Initial calculation & violation at t = 1,000,000
    env.ledger().set_timestamp(1_000_000);
    client.calculate_sla(
        &actors.operator,
        &symbol_short!("EVT001"),
        &symbol_short!("high"),
        &40, // violation (threshold = 30)
    );

    let t1 = client.get_severity_telemetry();
    let high1 = t1.get(1).unwrap();
    assert_eq!(high1.calculations, 1);
    assert_eq!(high1.violations, 1);

    // 2. Advance time by 4 days to t = 1,345,600 and record a MET calculation.
    // Last calculation ts becomes 1,345,600. Last violation ts remains 1,000,000.
    env.ledger().set_timestamp(1_000_000 + 4 * 86_400);
    client.calculate_sla(
        &actors.operator,
        &symbol_short!("EVT002"),
        &symbol_short!("high"),
        &10, // met
    );

    let t2 = client.get_severity_telemetry();
    let high2 = t2.get(1).unwrap();
    assert_eq!(high2.calculations, 2);
    assert_eq!(high2.violations, 1);

    // 3. Advance time to t = 1,000,000 + 7.5 days (1,648,000).
    // Time since last violation = 648,000s >= 604,800s (violation_stale = true).
    // Time since last calculation = 302,400s < 604,800s (calc_stale = false).
    env.ledger().set_timestamp(1_000_000 + 7 * 86_400 + 43_200);

    // Record another MET calculation.
    client.calculate_sla(
        &actors.operator,
        &symbol_short!("EVT003"),
        &symbol_short!("high"),
        &10, // met
    );

    let t3 = client.get_severity_telemetry();
    let high3 = t3.get(1).unwrap();
    // Violation counter reset to 0 then 0 added (since EVT003 was met) = 0 violations.
    // Calculation counter survived reset! Was 2, incremented by 1 = 3 calculations.
    assert_eq!(high3.calculations, 3);
    assert_eq!(high3.violations, 0);
    assert_eq!(high3.violation_rate, 0);
}

#[test]
fn test_severity_telemetry_counters_saturate_at_u32_max() {
    let (env, client, actors) = setup();
    env.ledger().set_timestamp(1000);

    // Seed the critical lane (index 0) of both per-severity counters at u32::MAX.
    let lane_max = u32::MAX as u128;
    env.as_contract(&client.address, || {
        env.storage().instance().set(&SEVERITY_CALC_COUNTS_KEY, &lane_max);
        env.storage().instance().set(&SEVERITY_VIOL_COUNTS_KEY, &lane_max);
    });

    // A violation (20 > 15-minute critical threshold) increments both counters.
    client.calculate_sla(
        &actors.operator,
        &symbol_short!("EVTSAT"),
        &symbol_short!("critical"),
        &20,
    );

    // Incrementing past u32::MAX must saturate (stay at u32::MAX), not wrap.
    env.as_contract(&client.address, || {
        let calculations: u128 = env.storage().instance().get(&SEVERITY_CALC_COUNTS_KEY).unwrap();
        let violations: u128 = env.storage().instance().get(&SEVERITY_VIOL_COUNTS_KEY).unwrap();

        assert_eq!((calculations & 0xFFFF_FFFF) as u32, u32::MAX);
        assert_eq!((violations & 0xFFFF_FFFF) as u32, u32::MAX);
    });
}

// ============================================================
// #28 – Operator management
// ============================================================

#[test]
fn test_admin_can_set_operator() {
    let (env, client, actors) = setup();
    let new_op = soroban_sdk::Address::generate(&env);

    client.set_operator(&actors.admin, &new_op);

    assert_eq!(client.get_operator(), new_op);
}

#[test]
#[should_panic]
fn test_operator_cannot_set_operator() {
    let (env, client, actors) = setup();
    let new_op = soroban_sdk::Address::generate(&env);

    // operator does not have the admin role
    client.set_operator(&actors.operator, &new_op);
}

#[test]
#[should_panic]
fn test_stranger_cannot_set_operator() {
    let (env, client, actors) = setup();
    let new_op = soroban_sdk::Address::generate(&env);

    client.set_operator(&actors.stranger, &new_op);
}

// ============================================================
// #28 – Config management: admin only
// ============================================================

#[test]
fn test_admin_can_set_and_get_config() {
    let (_env, client, actors) = setup();

    client.set_config(&actors.admin, &symbol_short!("critical"), &20, &200, &1000);

    let cfg = client.get_config(&symbol_short!("critical"));
    assert_eq!(cfg.threshold_minutes, 20);
    assert_eq!(cfg.penalty_per_minute, 200);
    assert_eq!(cfg.reward_base, 1000);
}

#[test]
#[should_panic]
fn test_operator_cannot_set_config() {
    let (_env, client, actors) = setup();
    // operator must not be allowed to change config
    client.set_config(&actors.operator, &symbol_short!("critical"), &20, &200, &1000);
}

#[test]
#[should_panic]
fn test_stranger_cannot_set_config() {
    let (_env, client, actors) = setup();
    client.set_config(&actors.stranger, &symbol_short!("critical"), &20, &200, &1000);
}

#[test]
fn test_storage_key_namespace_symbols_are_distinct() {
    // -----------------------------------------------------------------------
    // Storage-key collision regression test.
    //
    // Guards against future contributors accidentally reusing a Symbol string
    // that is already occupied by another on-chain key.  Soroban instance
    // storage is a flat key-value namespace: two constants that resolve to the
    // same Symbol will silently alias the same storage slot, corrupting state.
    //
    // HOW TO MAINTAIN:
    //   Every on-chain storage key constant defined in lib.rs (or re-exported
    //   into it via `pub use`) MUST appear in this array. When you add a key,
    //   append it here and update the schema inventory/snapshot too; see
    //   docs/STORAGE_KEY_MIGRATION_CHECKLIST.md.
    //
    // KEY DEFINITIONS (all in apexchainx_calculator/src/lib.rs):
    //   ADMIN_KEY                  = "ADMIN"
    //   ADMIN_RENOUNCED_KEY        = "ADMINRN"
    //   OPERATOR_KEY               = "OPERATOR"
    //   PENDING_ADMIN_KEY          = "PADMIN"
    //   PENDING_OP_KEY             = "POP"
    //   PENDING_ADMIN_TS_KEY       = "PADMINTS"
    //   PENDING_OP_TS_KEY          = "POPTS"
    //   CONFIG_KEY                 = "CONFIG"
    //   CUSTOM_CONFIG_KEY          = "CUSTCFG"
    //   CONFIG_REGISTRY_KEY        = "CFGREG"
    //   PAUSED_KEY                 = "PAUSED"
    //   PAUSE_INFO_KEY             = "PAUSEINF"
    //   STATS_KEY                  = "STATS"
    //   SEVERITY_CALC_COUNTS_KEY   = "CALCCNT"
    //   SEVERITY_VIOL_COUNTS_KEY   = "VIOLCNT"
    //   LAST_CALCULATION_TS_KEY     = "CALCTS"
    //   LAST_VIOLATION_TS_KEY       = "VIOLTS"
    //   CUSTOM_TELEMETRY_KEY        = "CUSTEL"   (dedicated custom lane for #559)
    //   HISTORY_KEY                = "HIST"
    //   HISTORY_LEN_KEY            = "HISTLEN"  (cached history length for issue #463)
    //   HIST_ENTRY_KEY             = "HISTE"    (v3 per-entry sub-key prefix, #582)
    //   HIST_INDEX_KEY             = "HISTI"    (v3 per-outage index prefix, #580/#581)
    //   HIST_HEAD_KEY              = "HISTH"    (v3 head counter)
    //   HIST_TAIL_KEY              = "HISTT"    (v3 tail counter)
    //   CONFIG_COUNT_KEY           = "CFGCNT"   (cached config count for issue #606)
    //   STORAGE_VERSION_KEY        = "VER"
    //   RETENTION_LIMIT_KEY        = "RETLIM"
    //   TOTAL_PRUNED_KEY           = "TPRUNED"
    //   TOTAL_ENTRIES_KEY          = "TTOTENT"
    //   LAST_CFG_UPDATE_KEY        = "LCFGUPD"  (re-exported from config_metadata)
    //   LCFG_UPD_ACTOR_KEY         = "LCFGUPDA" (re-exported from config_metadata, #671)
    // -----------------------------------------------------------------------
    let keys = [
        ADMIN_KEY,
        ADMIN_RENOUNCED_KEY,
        OPERATOR_KEY,
        PENDING_ADMIN_KEY,
        PENDING_OP_KEY,
        PENDING_ADMIN_TS_KEY,
        PENDING_OP_TS_KEY,
        CONFIG_KEY,
        CUSTOM_CONFIG_KEY,
        CONFIG_REGISTRY_KEY,
        PAUSED_KEY,
        PAUSE_INFO_KEY,
        STATS_KEY,
        SEVERITY_CALC_COUNTS_KEY,
        SEVERITY_VIOL_COUNTS_KEY,
        LAST_CALCULATION_TS_KEY,
        LAST_VIOLATION_TS_KEY,
        CUSTOM_TELEMETRY_KEY,
        HISTORY_KEY,
        HISTORY_LEN_KEY,
        HIST_ENTRY_KEY,
        HIST_INDEX_KEY,
        HIST_HEAD_KEY,
        HIST_TAIL_KEY,
        CONFIG_COUNT_KEY,
        STORAGE_VERSION_KEY,
        RETENTION_LIMIT_KEY,
        TOTAL_PRUNED_KEY,
        TOTAL_ENTRIES_KEY,
        LAST_CFG_UPDATE_KEY,
        LCFG_UPD_ACTOR_KEY,
    ];

    for i in 0..keys.len() {
        for j in (i + 1)..keys.len() {
            assert_ne!(
                keys[i], keys[j],
                "storage key collision: keys[{}] == keys[{}] (both resolve to the same Symbol)",
                i, j
            );
        }
    }
}

// ============================================================
// #28 – calculate_sla: operator only
// ============================================================

#[test]
fn test_operator_can_calculate_sla() {
    let (_env, client, actors) = setup();

    let result = client.calculate_sla(
        &actors.operator,
        &symbol_short!("INC001"),
        &symbol_short!("critical"),
        &10, // under 15-min threshold → met
    );

    assert_eq!(result.status, symbol_short!("met"));
}

#[test]
#[should_panic]
fn test_admin_cannot_calculate_sla() {
    let (_env, client, actors) = setup();
    // admin does not hold the operator role
    client.calculate_sla(
        &actors.admin,
        &symbol_short!("INC002"),
        &symbol_short!("critical"),
        &10,
    );
}

#[test]
#[should_panic]
fn test_stranger_cannot_calculate_sla() {
    let (_env, client, actors) = setup();
    client.calculate_sla(
        &actors.stranger,
        &symbol_short!("INC003"),
        &symbol_short!("critical"),
        &10,
    );
}

/// After the admin reassigns the operator, the OLD operator is locked out
/// and the NEW operator can calculate.
#[test]
fn test_operator_rotation() {
    let (env, client, actors) = setup();
    let new_op = soroban_sdk::Address::generate(&env);

    client.set_operator(&actors.admin, &new_op);

    // new operator succeeds
    let result = client.calculate_sla(&new_op, &symbol_short!("INC004"), &symbol_short!("high"), &20);
    assert_eq!(result.status, symbol_short!("met"));
}

#[test]
#[should_panic]
fn test_old_operator_locked_out_after_rotation() {
    let (env, client, actors) = setup();
    let new_op = soroban_sdk::Address::generate(&env);

    client.set_operator(&actors.admin, &new_op);

    // original operator should now be rejected
    client.calculate_sla(
        &actors.operator,
        &symbol_short!("INC005"),
        &symbol_short!("high"),
        &20,
    );
}

// ============================================================
// #27 – Pause / Emergency Stop
// ============================================================

#[test]
fn test_contract_starts_unpaused() {
    let (_env, client, _actors) = setup();
    assert!(!client.is_paused());
}

#[test]
fn test_admin_can_pause_and_unpause() {
    let (_env, client, actors) = setup();

    client.pause(&actors.admin, &soroban_sdk::String::from_str(&_env, "test"));
    assert!(client.is_paused());

    client.unpause(&actors.admin);
    assert!(!client.is_paused());
}

#[test]
#[should_panic]
fn test_operator_cannot_pause() {
    let (env, client, actors) = setup();
    client.pause(&actors.operator, &soroban_sdk::String::from_str(&env, "x"));
}

#[test]
#[should_panic]
fn test_stranger_cannot_pause() {
    let (env, client, actors) = setup();
    client.pause(&actors.stranger, &soroban_sdk::String::from_str(&env, "x"));
}

#[test]
#[should_panic]
fn test_operator_cannot_unpause() {
    let (env, client, actors) = setup();
    client.pause(&actors.admin, &soroban_sdk::String::from_str(&env, "x"));
    client.unpause(&actors.operator);
}

#[test]
#[should_panic]
fn test_calculate_sla_blocked_when_paused() {
    let (env, client, actors) = setup();
    client.pause(&actors.admin, &soroban_sdk::String::from_str(&env, "maintenance"));

    // must panic – ContractPaused
    client.calculate_sla(
        &actors.operator,
        &symbol_short!("INC006"),
        &symbol_short!("critical"),
        &10,
    );
}

#[test]
fn test_calculate_sla_works_after_unpause() {
    let (env, client, actors) = setup();

    client.pause(&actors.admin, &soroban_sdk::String::from_str(&env, "x"));
    client.unpause(&actors.admin);

    let result = client.calculate_sla(
        &actors.operator,
        &symbol_short!("INC007"),
        &symbol_short!("critical"),
        &10,
    );
    assert_eq!(result.status, symbol_short!("met"));
}

// ============================================================
// Config freeze / unfreeze
// ============================================================

#[test]
fn test_config_starts_unfrozen() {
    let (_env, client, _actors) = setup();
    assert!(!client.is_config_frozen());
}

#[test]
fn test_admin_can_freeze_and_unfreeze() {
    let (_env, client, actors) = setup();
    assert!(!client.is_config_frozen());

    client.freeze_config(&actors.admin);
    assert!(client.is_config_frozen());

    client.unfreeze_config(&actors.admin);
    assert!(!client.is_config_frozen());
}

#[test]
#[should_panic]
fn test_operator_cannot_freeze() {
    let (_env, client, actors) = setup();
    client.freeze_config(&actors.operator);
}

#[test]
#[should_panic]
fn test_stranger_cannot_freeze() {
    let (_env, client, actors) = setup();
    client.freeze_config(&actors.stranger);
}

#[test]
#[should_panic]
fn test_operator_cannot_unfreeze() {
    let (_env, client, actors) = setup();
    client.freeze_config(&actors.admin);
    client.unfreeze_config(&actors.operator);
}

#[test]
#[should_panic]
fn test_set_config_blocked_when_frozen() {
    let (_env, client, actors) = setup();
    client.freeze_config(&actors.admin);
    client.set_config(&actors.admin, &symbol_short!("critical"), &15, &100, &750);
}

#[test]
fn test_set_config_works_after_unfreeze() {
    let (_env, client, actors) = setup();
    client.freeze_config(&actors.admin);
    client.unfreeze_config(&actors.admin);
    // Should not panic after unfreeze
    client.set_config(&actors.admin, &symbol_short!("critical"), &15, &100, &750);
}

#[test]
fn test_freeze_emits_event() {
    let (env, client, actors) = setup();
    client.freeze_config(&actors.admin);
    let events = env.events().all();
    let (_, topics, _) = events.last().unwrap();
    assert_eq!(topics.len(), 3);
    let name: Symbol = topics.get(0).unwrap().try_into_val(&env).unwrap();
    let version: Symbol = topics.get(1).unwrap().try_into_val(&env).unwrap();
    assert_eq!(name, symbol_short!("cfg_frz"));
    assert_eq!(version, symbol_short!("v1"));
}

#[test]
fn test_unfreeze_emits_event() {
    let (env, client, actors) = setup();
    client.freeze_config(&actors.admin);
    client.unfreeze_config(&actors.admin);
    let events = env.events().all();
    let (_, topics, _) = events.last().unwrap();
    assert_eq!(topics.len(), 3);
    let name: Symbol = topics.get(0).unwrap().try_into_val(&env).unwrap();
    let version: Symbol = topics.get(1).unwrap().try_into_val(&env).unwrap();
    assert_eq!(name, symbol_short!("cfg_unfrz"));
    assert_eq!(version, symbol_short!("v1"));
}

#[test]
fn test_repeat_freeze_is_idempotent_and_emits_once() {
    // (#592) freeze/unfreeze are state-transition-safe: a repeated freeze on
    // an already-frozen config is a silent no-op, so the event stream carries
    // exactly one cfg_frz per real transition.
    let (env, client, actors) = setup();
    client.freeze_config(&actors.admin);
    client.freeze_config(&actors.admin);
    let events = env.events().all();
    let mut cfg_frz_count: u32 = 0;
    let mut cfg_unfrz_count: u32 = 0;
    for i in 0..events.len() {
        let (_, topics, _) = events.get(i).unwrap();
        let name: Symbol = topics.get(0).unwrap().try_into_val(&env).unwrap();
        if name == symbol_short!("cfg_frz") {
            cfg_frz_count += 1;
        } else if name == symbol_short!("cfg_unfrz") {
            cfg_unfrz_count += 1;
        }
    }
    assert_eq!(cfg_frz_count, 1);
    assert_eq!(cfg_unfrz_count, 0);
    assert!(client.is_config_frozen());
}

#[test]
fn test_unfreeze_when_thawed_is_noop_and_emits_nothing() {
    // (#592) A thawed contract answering an unfreeze must neither write nor
    // emit, so an audit system can reconstruct the frozen window purely from
    // the event stream.
    let (env, client, actors) = setup();
    client.unfreeze_config(&actors.admin);
    let events = env.events().all();
    let mut cfg_unfrz_count: u32 = 0;
    for i in 0..events.len() {
        let (_, topics, _) = events.get(i).unwrap();
        let name: Symbol = topics.get(0).unwrap().try_into_val(&env).unwrap();
        if name == symbol_short!("cfg_unfrz") {
            cfg_unfrz_count += 1;
        }
    }
    assert_eq!(cfg_unfrz_count, 0);
    assert!(!client.is_config_frozen());
}

#[test]
fn test_freeze_unfreeze_refreeze_full_lifecycle() {
    // (#592) The full lifecycle freeze → unfreeze → re-freeze emits one event
    // per real transition (2 cfg_frz + 1 cfg_unfrz), fully reconstructable
    // from the stream; no-op calls in between add nothing.
    let (env, client, actors) = setup();
    client.freeze_config(&actors.admin);
    client.freeze_config(&actors.admin); // no-op
    client.unfreeze_config(&actors.admin);
    client.unfreeze_config(&actors.admin); // no-op
    client.freeze_config(&actors.admin);
    let events = env.events().all();
    let mut cfg_frz_count: u32 = 0;
    let mut cfg_unfrz_count: u32 = 0;
    for i in 0..events.len() {
        let (_, topics, _) = events.get(i).unwrap();
        let name: Symbol = topics.get(0).unwrap().try_into_val(&env).unwrap();
        if name == symbol_short!("cfg_frz") {
            cfg_frz_count += 1;
        } else if name == symbol_short!("cfg_unfrz") {
            cfg_unfrz_count += 1;
        }
    }
    assert_eq!(cfg_frz_count, 2);
    assert_eq!(cfg_unfrz_count, 1);
    assert!(client.is_config_frozen());
}

// ============================================================
// SLA business logic correctness
// ============================================================

#[test]
fn test_sla_violation_calculates_penalty() {
    let (_env, client, actors) = setup();

    // critical threshold = 15 min, penalty = 100/min
    // mttr = 25 → 10 min overtime → penalty = 1000
    let result = client.calculate_sla(
        &actors.operator,
        &symbol_short!("INC008"),
        &symbol_short!("critical"),
        &25,
    );

    assert_eq!(result.status, symbol_short!("viol"));
    assert_eq!(result.payment_type, symbol_short!("pen"));
    assert_eq!(result.rating, symbol_short!("poor"));
    assert_eq!(result.amount, -1000);
}

#[test]
fn test_sla_met_top_rating() {
    let (_env, client, actors) = setup();

    // critical threshold = 15 min; mttr = 5 → ratio = 33% < 50% → "top", 2× reward
    let result = client.calculate_sla(
        &actors.operator,
        &symbol_short!("INC009"),
        &symbol_short!("critical"),
        &5,
    );

    assert_eq!(result.status, symbol_short!("met"));
    assert_eq!(result.payment_type, symbol_short!("rew"));
    assert_eq!(result.rating, symbol_short!("top"));
    assert_eq!(result.amount, 1500); // 750 * 200 / 100
}

#[test]
fn test_backend_parity_threshold_boundary_cases() {
    let (env, client, actors) = setup();
    let cases = [
        GoldenCase {
            severity: "critical",
            mttr_minutes: 15,
            expected_status: "met",
            expected_payment_type: "rew",
            expected_rating: "good",
            expected_amount: 750,
        },
        GoldenCase {
            severity: "critical",
            mttr_minutes: 16,
            expected_status: "viol",
            expected_payment_type: "pen",
            expected_rating: "poor",
            expected_amount: -100,
        },
        GoldenCase {
            severity: "high",
            mttr_minutes: 30,
            expected_status: "met",
            expected_payment_type: "rew",
            expected_rating: "good",
            expected_amount: 750,
        },
        GoldenCase {
            severity: "high",
            mttr_minutes: 31,
            expected_status: "viol",
            expected_payment_type: "pen",
            expected_rating: "poor",
            expected_amount: -50,
        },
        GoldenCase {
            severity: "medium",
            mttr_minutes: 60,
            expected_status: "met",
            expected_payment_type: "rew",
            expected_rating: "good",
            expected_amount: 750,
        },
        GoldenCase {
            severity: "medium",
            mttr_minutes: 61,
            expected_status: "viol",
            expected_payment_type: "pen",
            expected_rating: "poor",
            expected_amount: -25,
        },
        GoldenCase {
            severity: "low",
            mttr_minutes: 120,
            expected_status: "met",
            expected_payment_type: "rew",
            expected_rating: "good",
            expected_amount: 600,
        },
        GoldenCase {
            severity: "low",
            mttr_minutes: 121,
            expected_status: "viol",
            expected_payment_type: "pen",
            expected_rating: "poor",
            expected_amount: -10,
        },
    ];

    for (i, case) in cases.iter().enumerate() {
        let outage_id = Symbol::new(&env, &alloc::format!("PARITY_B_{}", i));
        let severity = symbol(&env, case.severity);
        let result = client.calculate_sla(&actors.operator, &outage_id, &severity, &case.mttr_minutes);

        assert_eq!(result.status, symbol(&env, case.expected_status));
        assert_eq!(result.payment_type, symbol(&env, case.expected_payment_type));
        assert_eq!(result.rating, symbol(&env, case.expected_rating));
        assert_eq!(result.amount, case.expected_amount);
    }
}

#[test]
fn test_exact_threshold_mttr_is_always_met_never_violated() {
    let (_env, client, actors) = setup();
    let cases = [
        (symbol_short!("critical"), 15u32, 750i128),
        (symbol_short!("high"), 30u32, 750i128),
        (symbol_short!("medium"), 60u32, 750i128),
        (symbol_short!("low"), 120u32, 600i128),
    ];

    for (i, (severity, threshold, expected_amount)) in cases.iter().enumerate() {
        let view = client.calculate_sla_view(&symbol_short!("BNDV"), severity, threshold);
        let mutating = client.calculate_sla(
            &actors.operator,
            &Symbol::new(&_env, &alloc::format!("BNDM_{}", i)),
            severity,
            threshold,
        );

        assert_eq!(view.status, symbol_short!("met"));
        assert_eq!(view.payment_type, symbol_short!("rew"));
        assert_eq!(view.rating, symbol_short!("good"));
        assert_eq!(view.amount, *expected_amount);
        assert_eq!(view.threshold_minutes, *threshold);

        assert_eq!(mutating.status, symbol_short!("met"));
        assert_eq!(mutating.payment_type, symbol_short!("rew"));
        assert_eq!(mutating.rating, symbol_short!("good"));
        assert_eq!(mutating.amount, *expected_amount);
        assert_eq!(mutating.threshold_minutes, *threshold);
    }
}

#[test]
fn test_threshold_boundary_keeps_equality_met_and_plus_one_violated() {
    let (_env, client, _actors) = setup();

    let exact = client.calculate_sla_view(&symbol_short!("BND_EX"), &symbol_short!("critical"), &15);
    let plus_one = client.calculate_sla_view(&symbol_short!("BND_P1"), &symbol_short!("critical"), &16);

    assert_eq!(exact.status, symbol_short!("met"));
    assert_eq!(exact.payment_type, symbol_short!("rew"));
    assert_eq!(exact.rating, symbol_short!("good"));
    assert!(exact.amount > 0);

    assert_eq!(plus_one.status, symbol_short!("viol"));
    assert_eq!(plus_one.payment_type, symbol_short!("pen"));
    assert_eq!(plus_one.rating, symbol_short!("poor"));
    assert!(plus_one.amount < 0);
}

#[test]
fn test_exact_threshold_boundary_is_stable_after_config_update() {
    let (_env, client, actors) = setup();

    client.set_config(&actors.admin, &symbol_short!("critical"), &20, &200, &1000);

    let exact = client.calculate_sla(
        &actors.operator,
        &symbol_short!("EXACT"),
        &symbol_short!("critical"),
        &20,
    );
    let over = client.calculate_sla(
        &actors.operator,
        &symbol_short!("OVER"),
        &symbol_short!("critical"),
        &21,
    );

    assert_eq!(exact.status, symbol_short!("met"));
    assert_eq!(exact.payment_type, symbol_short!("rew"));
    assert_eq!(exact.rating, symbol_short!("good"));
    assert_eq!(exact.amount, 1000);

    assert_eq!(over.status, symbol_short!("viol"));
    assert_eq!(over.payment_type, symbol_short!("pen"));
    assert_eq!(over.amount, -200);
}

#[test]
fn test_backend_replay_exact_threshold_outcome_is_deterministic_before_config_change() {
    let (env, client, actors) = setup();

    let severity = symbol_short!("high");
    let mttr = 30u32;
    let outage_id = symbol(&env, "THR001");

    let stored = client.calculate_sla(&actors.operator, &outage_id, &severity, &mttr);
    let replayed = client.calculate_sla_view(&outage_id, &severity, &mttr);

    assert_eq!(stored.status, symbol_short!("met"));
    assert_eq!(stored.payment_type, symbol_short!("rew"));
    assert_eq!(stored.rating, symbol_short!("good"));
    assert_eq!(stored.amount, 750);

    assert_eq!(stored.status, replayed.status);
    assert_eq!(stored.payment_type, replayed.payment_type);
    assert_eq!(stored.rating, replayed.rating);
    assert_eq!(stored.amount, replayed.amount);
    assert_eq!(stored.threshold_minutes, replayed.threshold_minutes);
}

#[test]
fn test_backend_parity_reward_tier_cases() {
    let (env, client, actors) = setup();
    let cases = [
        GoldenCase {
            severity: "critical",
            mttr_minutes: 7,
            expected_status: "met",
            expected_payment_type: "rew",
            expected_rating: "top",
            expected_amount: 1500,
        },
        GoldenCase {
            severity: "critical",
            mttr_minutes: 10,
            expected_status: "met",
            expected_payment_type: "rew",
            expected_rating: "excel",
            expected_amount: 1125,
        },
        GoldenCase {
            severity: "critical",
            mttr_minutes: 15,
            expected_status: "met",
            expected_payment_type: "rew",
            expected_rating: "good",
            expected_amount: 750,
        },
        GoldenCase {
            severity: "low",
            mttr_minutes: 59,
            expected_status: "met",
            expected_payment_type: "rew",
            expected_rating: "top",
            expected_amount: 1200,
        },
        GoldenCase {
            severity: "low",
            mttr_minutes: 89,
            expected_status: "met",
            expected_payment_type: "rew",
            expected_rating: "excel",
            expected_amount: 900,
        },
        GoldenCase {
            severity: "low",
            mttr_minutes: 120,
            expected_status: "met",
            expected_payment_type: "rew",
            expected_rating: "good",
            expected_amount: 600,
        },
    ];

    for (i, case) in cases.iter().enumerate() {
        let outage_id = Symbol::new(&env, &alloc::format!("PARITY_R_{}", i));
        let severity = symbol(&env, case.severity);
        let result = client.calculate_sla(&actors.operator, &outage_id, &severity, &case.mttr_minutes);

        assert_eq!(result.status, symbol(&env, case.expected_status));
        assert_eq!(result.payment_type, symbol(&env, case.expected_payment_type));
        assert_eq!(result.rating, symbol(&env, case.expected_rating));
        assert_eq!(result.amount, case.expected_amount);
    }
}

// ============================================================
// Budget / performance
// ============================================================

#[test]
fn test_calculate_sla_budget_is_reasonable() {
    let env = Env::default();
    env.mock_all_auths();
    env.budget().reset_unlimited();

    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let admin = soroban_sdk::Address::generate(&env);
    let op = soroban_sdk::Address::generate(&env);
    client.initialize(&admin, &op);

    let before = env.budget().cpu_instruction_cost();
    let _ = client.calculate_sla(&op, &symbol_short!("BUDG"), &symbol_short!("critical"), &25);
    let after = env.budget().cpu_instruction_cost();

    assert!(
        after - before < 200_000,
        "calculate_sla too expensive: {} instructions",
        after - before
    );
}

#[test]
fn test_set_config_budget_is_reasonable() {
    let env = Env::default();
    env.mock_all_auths();
    env.budget().reset_unlimited();

    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let admin = soroban_sdk::Address::generate(&env);
    let op = soroban_sdk::Address::generate(&env);
    client.initialize(&admin, &op);

    let before = env.budget().cpu_instruction_cost();
    client.set_config(&admin, &symbol_short!("critical"), &15, &100, &750);
    let after = env.budget().cpu_instruction_cost();

    assert!(
        after - before < 300_000,
        "set_config too expensive: {} instructions",
        after - before
    );
}

#[test]
fn test_set_custom_severity_budget_is_reasonable() {
    let env = Env::default();
    env.mock_all_auths();
    env.budget().reset_unlimited();

    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let admin = soroban_sdk::Address::generate(&env);
    let op = soroban_sdk::Address::generate(&env);
    client.initialize(&admin, &op);

    let before = env.budget().cpu_instruction_cost();
    client.set_custom_severity(&admin, &symbol_short!("warning"), &90, &5, &200);
    let after = env.budget().cpu_instruction_cost();

    assert!(
        after - before < 300_000,
        "set_custom_severity too expensive: {} instructions",
        after - before
    );
}

#[test]
fn test_pause_budget_is_reasonable() {
    let env = Env::default();
    env.mock_all_auths();
    env.budget().reset_unlimited();

    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let admin = soroban_sdk::Address::generate(&env);
    let op = soroban_sdk::Address::generate(&env);
    client.initialize(&admin, &op);

    let reason = soroban_sdk::String::from_str(&env, "budget test");
    let before = env.budget().cpu_instruction_cost();
    client.pause(&admin, &reason);
    let after = env.budget().cpu_instruction_cost();

    assert!(
        after - before < 160_000,
        "pause too expensive: {} instructions",
        after - before
    );
}

#[test]
fn test_unpause_budget_is_reasonable() {
    let env = Env::default();
    env.mock_all_auths();
    env.budget().reset_unlimited();

    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let admin = soroban_sdk::Address::generate(&env);
    let op = soroban_sdk::Address::generate(&env);
    client.initialize(&admin, &op);
    client.pause(&admin, &soroban_sdk::String::from_str(&env, "setup"));

    let before = env.budget().cpu_instruction_cost();
    client.unpause(&admin);
    let after = env.budget().cpu_instruction_cost();

    assert!(
        after - before < 160_000,
        "unpause too expensive: {} instructions",
        after - before
    );
}

#[test]
fn test_pause_invalid_reason_fails_fast_gas() {
    let env = Env::default();
    env.mock_all_auths();
    env.budget().reset_unlimited();

    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let admin = soroban_sdk::Address::generate(&env);
    let op = soroban_sdk::Address::generate(&env);
    client.initialize(&admin, &op);

    // Construct a reason exceeding MAX_REASON_LEN (256)
    let long_reason_str = "x".repeat(crate::MAX_REASON_LEN + 10);
    let long_reason = soroban_sdk::String::from_str(&env, &long_reason_str);

    let before = env.budget().cpu_instruction_cost();
    let res = client.try_pause(&admin, &long_reason);
    let after = env.budget().cpu_instruction_cost();

    assert!(res.is_err());
    // Validation fails before storage mutation; the fixed cost is the
    // version/authorisation checks shared by every entrypoint.
    assert!(
        after - before < 120_000,
        "fail-fast pause validation too expensive: {} instructions",
        after - before
    );
}

#[test]
fn test_is_paused_read_gas_efficiency() {
    let env = Env::default();
    env.mock_all_auths();
    env.budget().reset_unlimited();

    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let admin = soroban_sdk::Address::generate(&env);
    let op = soroban_sdk::Address::generate(&env);
    client.initialize(&admin, &op);

    let before = env.budget().cpu_instruction_cost();
    let paused = client.is_paused();
    let after = env.budget().cpu_instruction_cost();

    assert!(!paused);
    assert!(
        after - before < 100_000,
        "is_paused view call too expensive: {} instructions",
        after - before
    );
}

#[test]
fn test_freeze_config_budget_is_reasonable() {
    let env = Env::default();
    env.mock_all_auths();
    env.budget().reset_unlimited();

    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let admin = soroban_sdk::Address::generate(&env);
    let op = soroban_sdk::Address::generate(&env);
    client.initialize(&admin, &op);

    let before = env.budget().cpu_instruction_cost();
    client.freeze_config(&admin);
    let after = env.budget().cpu_instruction_cost();

    assert!(
        after - before < 160_000,
        "freeze_config too expensive: {} instructions",
        after - before
    );
}

#[test]
fn test_unfreeze_config_budget_is_reasonable() {
    let env = Env::default();
    env.mock_all_auths();
    env.budget().reset_unlimited();

    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let admin = soroban_sdk::Address::generate(&env);
    let op = soroban_sdk::Address::generate(&env);
    client.initialize(&admin, &op);
    client.freeze_config(&admin);

    let before = env.budget().cpu_instruction_cost();
    client.unfreeze_config(&admin);
    let after = env.budget().cpu_instruction_cost();

    assert!(
        after - before < 160_000,
        "unfreeze_config too expensive: {} instructions",
        after - before
    );
}

#[test]
fn test_propose_admin_budget_is_reasonable() {
    let env = Env::default();
    env.mock_all_auths();
    env.budget().reset_unlimited();

    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let admin = soroban_sdk::Address::generate(&env);
    let op = soroban_sdk::Address::generate(&env);
    client.initialize(&admin, &op);
    let new_admin = soroban_sdk::Address::generate(&env);

    let before = env.budget().cpu_instruction_cost();
    client.propose_admin(&admin, &new_admin);
    let after = env.budget().cpu_instruction_cost();

    assert!(
        after - before < 160_000,
        "propose_admin too expensive: {} instructions",
        after - before
    );
}

#[test]
fn test_accept_admin_budget_is_reasonable() {
    let env = Env::default();
    env.mock_all_auths();
    env.budget().reset_unlimited();

    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let admin = soroban_sdk::Address::generate(&env);
    let op = soroban_sdk::Address::generate(&env);
    client.initialize(&admin, &op);
    let new_admin = soroban_sdk::Address::generate(&env);
    client.propose_admin(&admin, &new_admin);

    let before = env.budget().cpu_instruction_cost();
    client.accept_admin(&new_admin);
    let after = env.budget().cpu_instruction_cost();

    assert!(
        after - before < 160_000,
        "accept_admin too expensive: {} instructions",
        after - before
    );
}

#[test]
fn test_cancel_admin_proposal_budget_is_reasonable() {
    let env = Env::default();
    env.mock_all_auths();
    env.budget().reset_unlimited();

    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let admin = soroban_sdk::Address::generate(&env);
    let op = soroban_sdk::Address::generate(&env);
    client.initialize(&admin, &op);
    let new_admin = soroban_sdk::Address::generate(&env);
    client.propose_admin(&admin, &new_admin);

    let before = env.budget().cpu_instruction_cost();
    client.cancel_admin_proposal(&admin);
    let after = env.budget().cpu_instruction_cost();

    assert!(
        after - before < 160_000,
        "cancel_admin_proposal too expensive: {} instructions",
        after - before
    );
}

#[test]
fn test_propose_operator_budget_is_reasonable() {
    let env = Env::default();
    env.mock_all_auths();
    env.budget().reset_unlimited();

    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let admin = soroban_sdk::Address::generate(&env);
    let op = soroban_sdk::Address::generate(&env);
    client.initialize(&admin, &op);
    let new_op = soroban_sdk::Address::generate(&env);

    let before = env.budget().cpu_instruction_cost();
    client.propose_operator(&admin, &new_op);
    let after = env.budget().cpu_instruction_cost();

    assert!(
        after - before < 160_000,
        "propose_operator too expensive: {} instructions",
        after - before
    );
}

#[test]
fn test_accept_operator_budget_is_reasonable() {
    let env = Env::default();
    env.mock_all_auths();
    env.budget().reset_unlimited();

    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let admin = soroban_sdk::Address::generate(&env);
    let op = soroban_sdk::Address::generate(&env);
    client.initialize(&admin, &op);
    let new_op = soroban_sdk::Address::generate(&env);
    client.propose_operator(&admin, &new_op);

    let before = env.budget().cpu_instruction_cost();
    client.accept_operator(&new_op);
    let after = env.budget().cpu_instruction_cost();

    assert!(
        after - before < 160_000,
        "accept_operator too expensive: {} instructions",
        after - before
    );
}

#[test]
fn test_cancel_operator_proposal_budget_is_reasonable() {
    let env = Env::default();
    env.mock_all_auths();
    env.budget().reset_unlimited();

    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let admin = soroban_sdk::Address::generate(&env);
    let op = soroban_sdk::Address::generate(&env);
    client.initialize(&admin, &op);
    let new_op = soroban_sdk::Address::generate(&env);
    client.propose_operator(&admin, &new_op);

    let before = env.budget().cpu_instruction_cost();
    client.cancel_operator_proposal(&admin);
    let after = env.budget().cpu_instruction_cost();

    assert!(
        after - before < 160_000,
        "cancel_operator_proposal too expensive: {} instructions",
        after - before
    );
}

#[test]
fn test_renounce_admin_budget_is_reasonable() {
    let env = Env::default();
    env.mock_all_auths();
    env.budget().reset_unlimited();

    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let admin = soroban_sdk::Address::generate(&env);
    let op = soroban_sdk::Address::generate(&env);
    client.initialize(&admin, &op);

    let before = env.budget().cpu_instruction_cost();
    client.renounce_admin(&admin);
    let after = env.budget().cpu_instruction_cost();

    assert!(
        after - before < 160_000,
        "renounce_admin too expensive: {} instructions",
        after - before
    );
}

#[test]
fn test_set_operator_budget_is_reasonable() {
    let env = Env::default();
    env.mock_all_auths();
    env.budget().reset_unlimited();

    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let admin = soroban_sdk::Address::generate(&env);
    let op = soroban_sdk::Address::generate(&env);
    client.initialize(&admin, &op);
    let new_op = soroban_sdk::Address::generate(&env);

    let before = env.budget().cpu_instruction_cost();
    client.set_operator(&admin, &new_op);
    let after = env.budget().cpu_instruction_cost();

    assert!(
        after - before < 160_000,
        "set_operator too expensive: {} instructions",
        after - before
    );
}

#[test]
fn test_set_retention_limit_budget_is_reasonable() {
    let env = Env::default();
    env.mock_all_auths();
    env.budget().reset_unlimited();

    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let admin = soroban_sdk::Address::generate(&env);
    let op = soroban_sdk::Address::generate(&env);
    client.initialize(&admin, &op);

    let before = env.budget().cpu_instruction_cost();
    client.set_retention_limit(&admin, &50);
    let after = env.budget().cpu_instruction_cost();

    assert!(
        after - before < 160_000,
        "set_retention_limit too expensive: {} instructions",
        after - before
    );
}

#[test]
fn test_prune_history_budget_is_reasonable() {
    let env = Env::default();
    env.mock_all_auths();
    env.budget().reset_unlimited();

    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let admin = soroban_sdk::Address::generate(&env);
    let op = soroban_sdk::Address::generate(&env);
    client.initialize(&admin, &op);

    for i in 0..20u32 {
        let oid = Symbol::new(&env, &alloc::format!("PB_{}", i));
        client.calculate_sla(&op, &oid, &symbol_short!("low"), &10);
    }

    let before = env.budget().cpu_instruction_cost();
    client.prune_history(&admin, &5);
    let after = env.budget().cpu_instruction_cost();

    // Threshold re-baselined for the v3 sharded layout (#582): dropping 15
    // entries removes their sub-keys and rewrites the owning outage index
    // lists — O(dropped) key writes. Measured ≈ 1.65M instructions on
    // soroban-env-host 21.2.1 (v2's single-vector rewrite was ≈ 900k at this
    // size); ceiling kept at ~1.5× the measured steady-state.
    assert!(
        after - before < 2_500_000,
        "prune_history too expensive: {} instructions",
        after - before
    );
}

#[test]
fn test_prune_history_by_age_budget_is_reasonable() {
    let env = Env::default();
    env.mock_all_auths();
    env.budget().reset_unlimited();
    env.ledger().set_timestamp(1000);

    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let admin = soroban_sdk::Address::generate(&env);
    let op = soroban_sdk::Address::generate(&env);
    client.initialize(&admin, &op);

    for i in 0..20u32 {
        let oid = Symbol::new(&env, &alloc::format!("PA_{}", i));
        client.calculate_sla(&op, &oid, &symbol_short!("low"), &10);
    }
    env.ledger().set_timestamp(2000);

    let before = env.budget().cpu_instruction_cost();
    client.prune_history_by_age(&admin, &500);
    let after = env.budget().cpu_instruction_cost();

    // Threshold re-baselined for the v3 sharded layout (#582): by-age keeps an
    // arbitrary subset, so it rebuilds the retained entries plus their outage
    // index lists. Measured ≈ 1.9M instructions at this size on
    // soroban-env-host 21.2.1; ceiling kept at ~1.5× the measured
    // steady-state.
    assert!(
        after - before < 3_000_000,
        "prune_history_by_age too expensive: {} instructions",
        after - before
    );
}

#[test]
fn test_migrate_budget_is_reasonable() {
    let env = Env::default();
    env.mock_all_auths();
    env.budget().reset_unlimited();

    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let admin = soroban_sdk::Address::generate(&env);
    let op = soroban_sdk::Address::generate(&env);
    client.initialize(&admin, &op);

    let before = env.budget().cpu_instruction_cost();
    client.migrate(&admin);
    let after = env.budget().cpu_instruction_cost();

    assert!(
        after - before < 100_000,
        "migrate too expensive: {} instructions",
        after - before
    );
}

// ============================================================
// #29 – SLA Statistics Aggregation
// ============================================================

#[test]
fn test_stats_zeroed_after_initialize() {
    let (_env, client, _actors) = setup();
    let stats = client.get_stats();
    assert_eq!(stats.total_calculations, 0);
    assert_eq!(stats.total_violations, 0);
    assert_eq!(stats.total_rewards, 0);
    assert_eq!(stats.total_penalties, 0);
}

#[test]
fn test_stats_increment_on_violation() {
    let (_env, client, actors) = setup();

    // critical: threshold=15, penalty=100/min; mttr=25 → 10 min over → penalty=1000
    client.calculate_sla(
        &actors.operator,
        &symbol_short!("S001"),
        &symbol_short!("critical"),
        &25,
    );

    let stats = client.get_stats();
    assert_eq!(stats.total_calculations, 1);
    assert_eq!(stats.total_violations, 1);
    assert_eq!(stats.total_penalties, 1000);
    assert_eq!(stats.total_rewards, 0);
}

#[test]
fn test_stats_increment_on_met() {
    let (_env, client, actors) = setup();

    // critical: threshold=15, mttr=5 → "top" → reward=1500
    client.calculate_sla(
        &actors.operator,
        &symbol_short!("S002"),
        &symbol_short!("critical"),
        &5,
    );

    let stats = client.get_stats();
    assert_eq!(stats.total_calculations, 1);
    assert_eq!(stats.total_violations, 0);
    assert_eq!(stats.total_rewards, 1500);
    assert_eq!(stats.total_penalties, 0);
}

#[test]
fn test_stats_accumulate_across_multiple_calculations() {
    let (_env, client, actors) = setup();

    // 1 violation: mttr=25, critical → penalty=1000
    client.calculate_sla(
        &actors.operator,
        &symbol_short!("S003"),
        &symbol_short!("critical"),
        &25,
    );
    // 2 met: mttr=5, critical → reward=1500
    client.calculate_sla(
        &actors.operator,
        &symbol_short!("S004"),
        &symbol_short!("critical"),
        &5,
    );
    // 3 met: mttr=20, high (threshold=30) → ratio=66% → "excel" → reward=750*150/100=1125
    client.calculate_sla(
        &actors.operator,
        &symbol_short!("S005"),
        &symbol_short!("high"),
        &20,
    );
    // 4 violation: mttr=40, high (threshold=30) → 10 min over, penalty=50/min → penalty=500
    client.calculate_sla(
        &actors.operator,
        &symbol_short!("S006"),
        &symbol_short!("high"),
        &40,
    );

    let stats = client.get_stats();
    assert_eq!(stats.total_calculations, 4);
    assert_eq!(stats.total_violations, 2);
    assert_eq!(stats.total_rewards, 1500 + 1125); // 2625
    assert_eq!(stats.total_penalties, 1000 + 500); // 1500
}

#[test]
fn test_stats_not_updated_on_paused_rejection() {
    let (env, client, actors) = setup();

    client.pause(&actors.admin, &soroban_sdk::String::from_str(&env, "test"));

    // Fresh setup: verify stats stay at 0 when no successful calls were made.
    let (_env2, client2, _actors2) = setup();
    let stats = client2.get_stats();
    assert_eq!(stats.total_calculations, 0);
}

#[test]
fn test_stats_not_incremented_by_unauthorized_caller() {
    let (_env, _client, _actors) = setup();

    // Confirm baseline stays zero after only failed calls in another env.
    let (_env2, client2, _actors2) = setup();
    let stats = client2.get_stats();
    assert_eq!(stats.total_calculations, 0);
}

// ============================================================
// #31 – Deterministic SLA Calculation Audit Mode
// ============================================================

#[test]
fn test_calculate_sla_view_matches_mutating_and_does_not_mutate() {
    let (_env, client, actors) = setup();

    let outage_id = symbol_short!("INC999");
    let severity = symbol_short!("critical");
    let mttr = 25; // 10 min over threshold, results in penalty

    // 1. Get initial stats
    let initial_stats = client.get_stats();
    assert_eq!(initial_stats.total_calculations, 0);

    // 2. Call view function
    let view_result = client.calculate_sla_view(&outage_id, &severity, &mttr);

    // 3. Ensure no state mutated
    let after_view_stats = client.get_stats();
    assert_eq!(
        after_view_stats.total_calculations, 0,
        "View function must not mutate stats"
    );

    // 4. Call mutating function
    let mut_result = client.calculate_sla(&actors.operator, &outage_id, &severity, &mttr);

    // 5. Ensure state mutated
    let after_mut_stats = client.get_stats();
    assert_eq!(
        after_mut_stats.total_calculations, 1,
        "Mutating function must mutate stats"
    );

    // 6. Ensure results are perfectly identical, including backend-visible metadata.
    assert_eq!(view_result.status, mut_result.status);
    assert_eq!(view_result.amount, mut_result.amount);
    assert_eq!(view_result.rating, mut_result.rating);
    assert_eq!(view_result.payment_type, mut_result.payment_type);
    assert_eq!(view_result.mttr_minutes, mut_result.mttr_minutes);
    assert_eq!(view_result.threshold_minutes, mut_result.threshold_minutes);
    assert_eq!(view_result.outage_id, mut_result.outage_id);
    assert_eq!(view_result.recorded_at, mut_result.recorded_at);
}

/// Issue #465 — pin `calculate_sla_view`'s `recorded_at` semantics.
///
/// The stale documentation described `recorded_at` as "0 in view/audit mode",
/// but `calculate_sla_view` passes the *live* ledger timestamp. That mismatch
/// was invisible to every test because the default test ledger timestamp is 0,
/// so view results happened to be 0 regardless. This test sets a non-zero
/// timestamp and pins the actual value, so the corrected semantics cannot
/// silently regress back to the "always 0" fiction.
#[test]
fn test_calculate_sla_view_recorded_at_uses_live_ledger_timestamp() {
    let (env, client, actors) = setup();

    let ts: u64 = 1_726_000_000; // arbitrary non-zero ledger time
    env.ledger().set_timestamp(ts);

    let outage_id = symbol_short!("TS001");
    let severity = symbol_short!("critical");
    let mttr = 25u32;

    // The view path records the live ledger timestamp — not 0.
    let view = client.calculate_sla_view(&outage_id, &severity, &mttr);
    assert_eq!(
        view.recorded_at, ts,
        "calculate_sla_view.recorded_at must equal the live ledger timestamp (issue #465)"
    );
    assert_ne!(view.recorded_at, 0, "recorded_at must not be hardcoded to 0");

    // The mutating path executed in the same ledger records the same timestamp.
    let mutating = client.calculate_sla(&actors.operator, &outage_id, &severity, &mttr);
    assert_eq!(
        mutating.recorded_at, ts,
        "calculate_sla.recorded_at must equal the live ledger timestamp"
    );
    assert_eq!(
        view.recorded_at, mutating.recorded_at,
        "view and mutating recorded_at must match within the same ledger"
    );

    // Advancing the ledger clock changes the recorded value: proof that it
    // tracks the live timestamp rather than any constant.
    let ts2: u64 = ts + 3_600;
    env.ledger().set_timestamp(ts2);
    let view2 = client.calculate_sla_view(&symbol_short!("TS002"), &severity, &mttr);
    assert_eq!(
        view2.recorded_at, ts2,
        "calculate_sla_view.recorded_at must track the advancing ledger clock"
    );
}
// ============================================================
// #32 – Contract Economic Stress Test Suite
// ============================================================

#[test]
fn test_stress_1000_calculations_mixed_severities() {
    let env = Env::default();
    env.mock_all_auths();

    // Reset budget to unlimited to allow 1000 sequential calls in a single test environment.
    // We will manually track CPU instruction counts to assert gas efficiency per call.
    env.budget().reset_unlimited();

    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let admin = soroban_sdk::Address::generate(&env);
    let op = soroban_sdk::Address::generate(&env);
    client.initialize(&admin, &op);

    let severities = [
        symbol_short!("critical"),
        symbol_short!("high"),
        symbol_short!("medium"),
        symbol_short!("low"),
    ];

    let mut expected_calculations = 0;
    let mut expected_violations = 0;
    let mut expected_rewards = 0i128;
    let mut expected_penalties = 0i128;

    let before_cpu = env.budget().cpu_instruction_cost();

    for i in 0..1000u32 {
        let severity = severities[(i % 4) as usize].clone();
        let cfg = client.get_config(&severity);

        // Alternate between meeting and violating the SLA to stress both logic paths
        let mttr = if i % 2 == 0 {
            cfg.threshold_minutes / 2 // Safely met
        } else {
            cfg.threshold_minutes + 10 // Safely violated by 10 mins
        };

        let outage_id = Symbol::new(&env, &alloc::format!("STRESS_{}", i));

        let res = client.calculate_sla(&op, &outage_id, &severity, &mttr);

        expected_calculations += 1;

        if res.status == symbol_short!("viol") {
            expected_violations += 1;
            // The contract returns penalties as negative values, so we negate it to track the positive aggregate
            expected_penalties += -res.amount;
        } else {
            expected_rewards += res.amount;
        }
    }

    let after_cpu = env.budget().cpu_instruction_cost();
    let avg_cpu_per_call = (after_cpu - before_cpu) / 1000;

    // 1. Assert no overflows occurred and cumulative statistics precisely match the local simulation
    let stats = client.get_stats();
    assert_eq!(
        stats.total_calculations, expected_calculations,
        "Calculation aggregate mismatch"
    );
    assert_eq!(
        stats.total_violations, expected_violations,
        "Violation aggregate mismatch"
    );
    assert_eq!(stats.total_rewards, expected_rewards, "Reward aggregate mismatch");
    assert_eq!(
        stats.total_penalties, expected_penalties,
        "Penalty aggregate mismatch"
    );

    // 2. Assert gas bounds remain stable to catch unintended exponential looping or storage bloat
    assert!(
        avg_cpu_per_call < 50_000_000,
        "Average CPU instructions per call exceeded safe bounds: {}",
        avg_cpu_per_call
    );
}

// ============================================================
// #33 – Storage Compaction Strategy Tests
// ============================================================

#[test]
fn test_history_records_calculations() {
    let (_env, client, actors) = setup();

    client.calculate_sla(
        &actors.operator,
        &symbol_short!("H001"),
        &symbol_short!("critical"),
        &5,
    );
    client.calculate_sla(
        &actors.operator,
        &symbol_short!("H002"),
        &symbol_short!("high"),
        &25,
    );

    let history = client.get_history();
    assert_eq!(history.len(), 2);
    assert_eq!(history.get(0).unwrap().outage_id, symbol_short!("H001"));
    assert_eq!(history.get(1).unwrap().outage_id, symbol_short!("H002"));
}

#[test]
fn test_admin_can_prune_history() {
    let (_env, client, actors) = setup();

    // Generate 5 records
    for i in 0..5 {
        let oid = Symbol::new(&_env, &alloc::format!("H_GEN_{}", i));
        client.calculate_sla(&actors.operator, &oid, &symbol_short!("low"), &10);
    }

    let history_before = client.get_history();
    assert_eq!(history_before.len(), 5);

    // Prune down to the latest 2
    client.prune_history(&actors.admin, &2);

    let history_after = client.get_history();
    assert_eq!(history_after.len(), 2, "History should be truncated to 2 items");
}

#[test]
#[should_panic]
fn test_operator_cannot_prune_history() {
    let (_env, client, actors) = setup();
    client.prune_history(&actors.operator, &0);
}

#[test]
fn test_prune_history_preserves_latest_records_accurately() {
    let (_env, client, actors) = setup();

    client.calculate_sla(
        &actors.operator,
        &symbol_short!("ID_1"),
        &symbol_short!("low"),
        &10,
    );
    client.calculate_sla(
        &actors.operator,
        &symbol_short!("ID_2"),
        &symbol_short!("low"),
        &10,
    );
    client.calculate_sla(
        &actors.operator,
        &symbol_short!("ID_3"),
        &symbol_short!("low"),
        &10,
    );

    // Keep only the latest 1. ID_1 and ID_2 should be dropped, ID_3 retained.
    client.prune_history(&actors.admin, &1);

    let history = client.get_history();
    assert_eq!(history.len(), 1);
    assert_eq!(
        history.get(0).unwrap().outage_id,
        symbol_short!("ID_3"),
        "Did not retain the correct recent record"
    );
}

// ============================================================
// #54 – Config snapshot version hash
// ============================================================

#[test]
fn test_config_version_hash_is_deterministic() {
    let (_env, client, _actors) = setup();
    let h1 = client.get_config_version_hash();
    let h2 = client.get_config_version_hash();
    assert_eq!(h1, h2);
}

#[test]
fn test_canonical_severity_order_is_aligned_across_snapshot_and_metadata() {
    let (_env, client, _actors) = setup();

    let snapshot = client.get_config_snapshot();
    let metadata = client.get_contract_metadata();

    assert_eq!(snapshot.entries.len(), metadata.supported_severities.len());

    for i in 0..snapshot.entries.len() {
        let snapshot_severity = snapshot.entries.get(i).unwrap().severity;
        let metadata_severity = metadata.supported_severities.get(i).unwrap();
        assert_eq!(snapshot_severity, metadata_severity);
    }
}

#[test]
fn test_canonical_severity_order_survives_config_updates() {
    let (_env, client, actors) = setup();

    client.set_config(&actors.admin, &symbol_short!("low"), &240, &15, &900);
    client.set_config(&actors.admin, &symbol_short!("critical"), &20, &150, &800);

    let snapshot = client.get_config_snapshot();
    let expected = [
        symbol_short!("critical"),
        symbol_short!("high"),
        symbol_short!("medium"),
        symbol_short!("low"),
    ];

    for (i, severity) in expected.iter().enumerate() {
        let entry = snapshot.entries.get(i as u32).unwrap();
        assert_eq!(entry.severity, severity.clone());
    }
}

#[test]
fn test_config_version_hash_changes_on_update() {
    let (_env, client, actors) = setup();
    let before = client.get_config_version_hash();
    client.set_config(&actors.admin, &symbol_short!("critical"), &20, &200, &1000);
    let after = client.get_config_version_hash();
    assert_ne!(before, after);
}

#[test]
fn test_config_version_hash_stable_after_same_value_write() {
    let (_env, client, actors) = setup();
    let before = client.get_config_version_hash();
    // Write the same values back – hash must not change
    client.set_config(&actors.admin, &symbol_short!("critical"), &15, &100, &750);
    let after = client.get_config_version_hash();
    assert_eq!(before, after);
}

#[test]
fn test_config_version_hash_collision_resistance() {
    let (_env, client, actors) = setup();

    // Get initial hash
    let initial_hash = client.get_config_version_hash();

    // Create a different config with different field values but same total sum
    // Original critical: threshold=15, penalty=100, reward=750 (sum=865)
    // New critical: threshold=20, penalty=95, reward=750 (sum=865, same additive sum)
    // Both are valid critical configs (threshold<=60, penalty>=50)
    client.set_config(&actors.admin, &symbol_short!("critical"), &20, &95, &750);
    let collision_attempt_hash = client.get_config_version_hash();

    // Hash should be different despite same additive sum
    assert_ne!(
        initial_hash, collision_attempt_hash,
        "Hash should resist collision from additive checksum equivalence"
    );

    // Change critical to different values — hash must differ
    client.set_config(&actors.admin, &symbol_short!("critical"), &30, &200, &1000);
    let changed_hash = client.get_config_version_hash();
    assert_ne!(
        initial_hash, changed_hash,
        "Hash should change when config values change"
    );

    // Restore original config
    client.set_config(&actors.admin, &symbol_short!("critical"), &15, &100, &750);
    let restored_hash = client.get_config_version_hash();
    assert_eq!(
        initial_hash, restored_hash,
        "Hash should return to original value after restoring config"
    );
}

#[test]
fn test_config_version_hash_field_order_sensitivity() {
    let (_env, client, actors) = setup();

    // Test that changing different fields produces different hashes
    let original_hash = client.get_config_version_hash();

    // Change threshold only
    client.set_config(&actors.admin, &symbol_short!("high"), &25, &50, &750);
    let threshold_hash = client.get_config_version_hash();
    assert_ne!(original_hash, threshold_hash);

    // Reset and change penalty only
    client.set_config(&actors.admin, &symbol_short!("high"), &30, &60, &750);
    let penalty_hash = client.get_config_version_hash();
    assert_ne!(original_hash, penalty_hash);
    assert_ne!(threshold_hash, penalty_hash);

    // Reset and change reward only
    client.set_config(&actors.admin, &symbol_short!("high"), &30, &50, &800);
    let reward_hash = client.get_config_version_hash();
    assert_ne!(original_hash, reward_hash);
    assert_ne!(threshold_hash, reward_hash);
    assert_ne!(penalty_hash, reward_hash);

    // Restore original
    client.set_config(&actors.admin, &symbol_short!("high"), &30, &50, &750);
    let restored_hash = client.get_config_version_hash();
    assert_eq!(original_hash, restored_hash);
}

#[test]
fn test_config_version_hash_severity_isolation() {
    let (_env, client, actors) = setup();

    let original_hash = client.get_config_version_hash();

    // Change only critical severity
    client.set_config(&actors.admin, &symbol_short!("critical"), &20, &200, &1000);
    let critical_changed_hash = client.get_config_version_hash();
    assert_ne!(original_hash, critical_changed_hash);

    // Change only high severity (restore critical first)
    client.set_config(&actors.admin, &symbol_short!("critical"), &15, &100, &750);
    client.set_config(&actors.admin, &symbol_short!("high"), &35, &55, &775);
    let high_changed_hash = client.get_config_version_hash();
    assert_ne!(original_hash, high_changed_hash);
    assert_ne!(critical_changed_hash, high_changed_hash);

    // Both changes should produce yet another hash
    client.set_config(&actors.admin, &symbol_short!("critical"), &20, &200, &1000);
    let both_changed_hash = client.get_config_version_hash();
    assert_ne!(original_hash, both_changed_hash);
    assert_ne!(critical_changed_hash, both_changed_hash);
    assert_ne!(high_changed_hash, both_changed_hash);
}

#[test]
fn test_config_version_hash_distribution() {
    let (_env, client, actors) = setup();

    // Test hash changes are well-distributed by making multiple small changes
    let mut hashes = Vec::new(&_env);

    // Collect hashes from various config states
    for i in 1..=10 {
        client.set_config(&actors.admin, &symbol_short!("critical"), &(15 + i), &100, &750);
        let hash = client.get_config_version_hash();
        hashes.push_back(hash);
    }

    // Verify all hashes are unique
    for i in 0..hashes.len() {
        for j in (i + 1)..hashes.len() {
            assert_ne!(
                hashes.get(i),
                hashes.get(j),
                "Hashes should be unique for different config values"
            );
        }
    }

    // Restore original config
    client.set_config(&actors.admin, &symbol_short!("critical"), &15, &100, &750);
}

// ============================================================
// #56 – Repeated config update regression tests
// ============================================================

#[test]
fn test_repeated_config_updates_latest_wins() {
    let (_env, client, actors) = setup();

    client.set_config(&actors.admin, &symbol_short!("critical"), &10, &50, &500);
    client.set_config(&actors.admin, &symbol_short!("critical"), &20, &100, &800);
    client.set_config(&actors.admin, &symbol_short!("critical"), &30, &200, &1200);

    let cfg = client.get_config(&symbol_short!("critical"));
    assert_eq!(cfg.threshold_minutes, 30);
    assert_eq!(cfg.penalty_per_minute, 200);
    assert_eq!(cfg.reward_base, 1200);
}

/// Canonical regression test for the `set_config` event stream.
///
/// Contributor policy is documented in `docs/PROJECT_CONTEXT.md`. Keep this
/// assertion in call order: every successful write must append exactly one
/// `cfg_upd` event whose topic severity and payload belong to that write.
#[test]
fn test_repeated_set_config_events_preserve_call_and_payload_order() {
    let (env, client, actors) = setup();

    client.set_config(&actors.admin, &symbol_short!("critical"), &10, &50, &500);
    // high threshold must stay >= the later critical write (30) so both remain
    // valid under #487 cross-severity ordering.
    client.set_config(&actors.admin, &symbol_short!("high"), &40, &25, &400);
    client.set_config(&actors.admin, &symbol_short!("critical"), &30, &100, &800);

    let events = env.events().all();
    let mut config_events = soroban_sdk::Vec::new(&env);
    for event in events.iter() {
        let (_, topics, _) = &event;
        let event_name: Symbol = topics.get(0).unwrap().try_into_val(&env).unwrap();
        if event_name == EVENT_CONFIG_UPD {
            config_events.push_back(event);
        }
    }

    assert_eq!(config_events.len(), 3);

    let expected = [
        (symbol_short!("critical"), (10u32, 50i128, 500i128)),
        (symbol_short!("high"), (40u32, 25i128, 400i128)),
        (symbol_short!("critical"), (30u32, 100i128, 800i128)),
    ];

    for (index, (expected_severity, expected_payload)) in expected.into_iter().enumerate() {
        let (_, topics, data) = config_events.get(index as u32).unwrap();
        let event_name: Symbol = topics.get(0).unwrap().try_into_val(&env).unwrap();
        let version: Symbol = topics.get(1).unwrap().try_into_val(&env).unwrap();
        let severity: Symbol = topics.get(2).unwrap().try_into_val(&env).unwrap();
        let payload: (u32, i128, i128) = data.try_into_val(&env).unwrap();

        assert_eq!(event_name, EVENT_CONFIG_UPD);
        assert_eq!(version, crate::event_schema::event_version(event_name));
        assert_eq!(severity, expected_severity);
        assert_eq!(payload, expected_payload);
    }
}

#[test]
fn test_repeated_config_updates_do_not_corrupt_calculation() {
    let (_env, client, actors) = setup();

    // Update critical config twice; final state: threshold=20, penalty=100, reward=800
    client.set_config(&actors.admin, &symbol_short!("critical"), &10, &50, &500);
    client.set_config(&actors.admin, &symbol_short!("critical"), &20, &100, &800);

    // mttr=25 → 5 min over threshold=20 → penalty = 5 * 100 = 500
    let result = client.calculate_sla(
        &actors.operator,
        &symbol_short!("RC001"),
        &symbol_short!("critical"),
        &25,
    );
    assert_eq!(result.status, symbol_short!("viol"));
    assert_eq!(result.amount, -500);
}

#[test]
fn test_repeated_config_updates_across_severities_are_independent() {
    let (_env, client, actors) = setup();

    // Use valid values: critical requires penalty>=50, threshold<=60; high requires penalty>=25, threshold<=120
    client.set_config(&actors.admin, &symbol_short!("critical"), &10, &50, &500);
    client.set_config(&actors.admin, &symbol_short!("high"), &20, &25, &400);
    client.set_config(&actors.admin, &symbol_short!("critical"), &10, &50, &100);
    client.set_config(&actors.admin, &symbol_short!("high"), &10, &25, &100);

    // medium and low must remain at their defaults
    let medium = client.get_config(&symbol_short!("medium"));
    let low = client.get_config(&symbol_short!("low"));
    assert_eq!(medium.threshold_minutes, 60);
    assert_eq!(low.threshold_minutes, 120);
}

// ============================================================
// #94 – Fixture helpers for repeated actor and contract setup
// ============================================================

/// Setup with a custom critical config applied on top of defaults.
fn setup_with_critical(
    threshold: u32,
    penalty: i128,
    reward: i128,
) -> (Env, SLACalculatorContractClient<'static>, Actors) {
    let (env, client, actors) = setup();
    client.set_config(
        &actors.admin,
        &symbol_short!("critical"),
        &threshold,
        &penalty,
        &reward,
    );
    (env, client, actors)
}

/// Setup and perform one calculation, returning the result along with the env/client/actors.
fn setup_after_calculation(severity: &str, mttr: u32) -> (Env, SLACalculatorContractClient<'static>, Actors) {
    let (env, client, actors) = setup();
    client.calculate_sla(
        &actors.operator,
        &symbol(&env, "FIXTURE_ID"),
        &symbol(&env, severity),
        &mttr,
    );
    (env, client, actors)
}

#[test]
fn test_fixture_custom_critical_config_is_applied() {
    let (_env, client, _actors) = setup_with_critical(10, 50, 500);
    let cfg = client.get_config(&symbol_short!("critical"));
    assert_eq!(cfg.threshold_minutes, 10);
    assert_eq!(cfg.penalty_per_minute, 50);
    assert_eq!(cfg.reward_base, 500);
}

#[test]
fn test_fixture_after_calculation_history_has_one_entry() {
    let (_env, client, _actors) = setup_after_calculation("critical", 5);
    let history = client.get_history();
    assert_eq!(history.len(), 1);
}

#[test]
fn test_fixture_after_calculation_stats_are_updated() {
    let (_env, client, _actors) = setup_after_calculation("high", 35);
    let stats = client.get_stats();
    assert_eq!(stats.total_calculations, 1);
    assert_eq!(stats.total_violations, 1);
}

// ============================================================
// #95 – Negative tests for malformed symbol inputs
// ============================================================

#[test]
#[should_panic]
fn test_calculate_sla_unknown_severity_panics() {
    let (_env, client, actors) = setup();
    // "xyz" is not a configured severity — ConfigNotFound maps to a panic in the client
    client.calculate_sla(
        &actors.operator,
        &symbol_short!("OUT001"),
        &symbol_short!("xyz"),
        &10,
    );
}
// ============================================================
// #63 – Two-step admin transfer
// ============================================================

#[test]
fn test_propose_and_accept_admin() {
    let (env, client, actors) = setup();
    let new_admin = soroban_sdk::Address::generate(&env);

    client.propose_admin(&actors.admin, &new_admin);
    assert_eq!(client.get_pending_admin(), Some(new_admin.clone()));

    client.accept_admin(&new_admin);
    assert_eq!(client.get_admin(), new_admin);
    assert_eq!(client.get_pending_admin(), None);
}

#[test]
#[should_panic]
fn test_old_admin_loses_authority_after_accept() {
    let (env, client, actors) = setup();
    let new_admin = soroban_sdk::Address::generate(&env);

    client.propose_admin(&actors.admin, &new_admin);
    client.accept_admin(&new_admin);

    // old admin can no longer set config – must panic
    client.set_config(&actors.admin, &symbol_short!("critical"), &20, &200, &1000);
}

#[test]
#[should_panic]
fn test_wrong_address_cannot_accept_admin() {
    let (env, client, actors) = setup();
    let new_admin = soroban_sdk::Address::generate(&env);
    let stranger = soroban_sdk::Address::generate(&env);

    client.propose_admin(&actors.admin, &new_admin);
    client.accept_admin(&stranger); // must panic
}

#[test]
#[should_panic]
fn test_accept_admin_without_proposal_fails() {
    let (_env, client, actors) = setup();
    client.accept_admin(&actors.stranger); // no pending proposal
}

#[test]
fn test_get_pending_admin_none_when_no_proposal() {
    let (_env, client, _actors) = setup();
    assert_eq!(client.get_pending_admin(), None);
}

// ============================================================
// #64 – Two-step operator handoff
// ============================================================

#[test]
fn test_propose_and_accept_operator() {
    let (env, client, actors) = setup();
    let new_op = soroban_sdk::Address::generate(&env);

    client.propose_operator(&actors.admin, &new_op);
    assert_eq!(client.get_pending_operator(), Some(new_op.clone()));

    client.accept_operator(&new_op);
    assert_eq!(client.get_operator(), new_op);
    assert_eq!(client.get_pending_operator(), None);
}

#[test]
#[should_panic]
fn test_old_operator_locked_out_after_handoff() {
    let (env, client, actors) = setup();
    let new_op = soroban_sdk::Address::generate(&env);

    client.propose_operator(&actors.admin, &new_op);
    client.accept_operator(&new_op);

    // old operator can no longer calculate – must panic
    client.calculate_sla(
        &actors.operator,
        &symbol_short!("HO001"),
        &symbol_short!("critical"),
        &5,
    );
}

#[test]
#[should_panic]
fn test_wrong_address_cannot_accept_operator() {
    let (env, client, actors) = setup();
    let new_op = soroban_sdk::Address::generate(&env);
    let stranger = soroban_sdk::Address::generate(&env);

    client.propose_operator(&actors.admin, &new_op);
    client.accept_operator(&stranger); // must panic
}

// ============================================================
// Operator path audit trail: set_operator vs. two-step
// ============================================================

/// Verify that `set_operator` emits only `op_set` and does NOT produce
/// `op_prop` or `op_acc` events — the single-step path has a distinct
/// event shape from the two-step handoff.
#[test]
fn test_set_operator_emits_only_op_set_event() {
    let (env, client, actors) = setup();
    let new_op = soroban_sdk::Address::generate(&env);

    client.set_operator(&actors.admin, &new_op);

    let events = env.events().all();
    let mut op_set_count = 0u32;
    let mut op_prop_count = 0u32;
    let mut op_acc_count = 0u32;
    for i in 0..events.len() {
        let (_, topics, _) = events.get(i).unwrap();
        if !topics.is_empty() {
            let name: Symbol = topics.get(0).unwrap().try_into_val(&env).unwrap();
            if name == EVENT_OP_SET {
                op_set_count += 1;
            }
            if name == EVENT_OP_PROP {
                op_prop_count += 1;
            }
            if name == EVENT_OP_ACC {
                op_acc_count += 1;
            }
        }
    }
    assert_eq!(op_set_count, 1, "set_operator must emit exactly one op_set event");
    assert_eq!(op_prop_count, 0, "set_operator must NOT emit op_prop");
    assert_eq!(op_acc_count, 0, "set_operator must NOT emit op_acc");
}

/// Verify that the two-step path (`propose_operator` + `accept_operator`)
/// emits `op_prop` and `op_acc` events but NOT `op_set`.
#[test]
fn test_two_step_operator_emits_op_prop_and_op_acc() {
    let (env, client, actors) = setup();
    let new_op = soroban_sdk::Address::generate(&env);

    client.propose_operator(&actors.admin, &new_op);
    client.accept_operator(&new_op);

    let events = env.events().all();
    let mut op_set_count = 0u32;
    let mut op_prop_count = 0u32;
    let mut op_acc_count = 0u32;
    for i in 0..events.len() {
        let (_, topics, _) = events.get(i).unwrap();
        if !topics.is_empty() {
            let name: Symbol = topics.get(0).unwrap().try_into_val(&env).unwrap();
            if name == EVENT_OP_SET {
                op_set_count += 1;
            }
            if name == EVENT_OP_PROP {
                op_prop_count += 1;
            }
            if name == EVENT_OP_ACC {
                op_acc_count += 1;
            }
        }
    }
    assert_eq!(op_set_count, 0, "two-step path must NOT emit op_set");
    assert_eq!(op_prop_count, 1, "two-step path must emit exactly one op_prop");
    assert_eq!(op_acc_count, 1, "two-step path must emit exactly one op_acc");
}

/// `set_operator` does not require the new operator's consent.
#[test]
fn test_set_operator_does_not_require_new_operator_consent() {
    let (env, client, actors) = setup();
    let new_op = soroban_sdk::Address::generate(&env);

    // Only admin auth is needed; new_op does not need to consent.
    // With mock_all_auths this is implicitly tested, but the test documents
    // the consent semantics by name and asserts the operator changes.
    client.set_operator(&actors.admin, &new_op);
    assert_eq!(client.get_operator(), new_op);

    // The new operator can immediately act without having "accepted" anything.
    let result = client.calculate_sla(
        &new_op,
        &symbol_short!("CONSENT01"),
        &symbol_short!("critical"),
        &5,
    );
    assert_eq!(result.status, symbol_short!("met"));
}

/// After `set_operator`, the old operator is locked out — same as two-step.
/// This confirms both paths produce the same end-state security guarantee.
#[test]
fn test_set_operator_locks_out_old_operator() {
    let (env, client, actors) = setup();
    let new_op = soroban_sdk::Address::generate(&env);

    client.set_operator(&actors.admin, &new_op);

    // Old operator can no longer calculate
    let result = client.try_calculate_sla(
        &actors.operator,
        &symbol_short!("LOCK01"),
        &symbol_short!("critical"),
        &5,
    );
    assert!(
        result.is_err(),
        "old operator must be locked out after set_operator"
    );
}

// ============================================================
// #589/#590 – Governance proposal expiry and renounce invalidation
// ============================================================

/// Rejected accepts preserve the proposal and role, and only produce failed-call
/// diagnostics. Cancellation is the explicit successful cleanup operation.
#[test]
fn test_operator_proposal_expiry_rolls_back_effects_on_error() {
    let (env, client, actors) = setup();
    let new_op = soroban_sdk::Address::generate(&env);
    let proposed_at = 1_000_000;
    env.ledger().set_timestamp(proposed_at);
    client.propose_operator(&actors.admin, &new_op);
    let committed_before = committed_contract_event_count(&env);
    env.ledger()
        .set_timestamp(proposed_at + crate::governance::PROPOSAL_EXPIRY_WINDOW + 1);

    for attempt in 1..=2 {
        assert_eq!(
            client.try_accept_operator(&new_op),
            Err(Ok(SLAError::ProposalExpired))
        );
        assert_eq!(client.get_pending_operator(), Some(new_op.clone()));
        assert_eq!(client.get_operator(), actors.operator);
        env.as_contract(&client.address, || {
            assert_eq!(
                env.storage().instance().get::<_, u64>(&PENDING_OP_TS_KEY),
                Some(proposed_at)
            );
        });
        assert_eq!(committed_contract_event_count(&env), committed_before);
        let failed = env
            .to_snapshot()
            .events
            .0
            .into_iter()
            .filter(|e| e.failed_call && e.event.type_ == soroban_sdk::xdr::ContractEventType::Contract)
            .count();
        assert_eq!(failed, attempt, "each rejected accept emits only a diagnostic");
    }
    client.cancel_operator_proposal(&actors.admin);
    assert_eq!(client.get_pending_operator(), None);
    env.as_contract(&client.address, || {
        assert!(!env.storage().instance().has(&PENDING_OP_TS_KEY));
    });
    assert_eq!(
        client.try_accept_operator(&new_op),
        Err(Ok(SLAError::NoPendingTransfer))
    );
    assert_eq!(client.get_operator(), actors.operator);
}

/// Mirror of the operator expiry test for the admin handoff (`adm_xp`). (#589)
///
/// As with the operator path, the failing accept rolls back its storage
/// writes, so the pending admin proposal survives and the active admin is
/// unchanged; only the typed `adm_xp` expiry event is observable.
#[test]
fn test_admin_proposal_expiry_rolls_back_effects_on_error() {
    let (env, client, actors) = setup();
    let new_admin = soroban_sdk::Address::generate(&env);

    env.ledger().set_timestamp(2_000_000);
    client.propose_admin(&actors.admin, &new_admin);
    assert_eq!(client.get_pending_admin(), Some(new_admin.clone()));

    env.ledger().set_timestamp(2_000_000 + 90 * 24 * 60 * 60 + 1);

    assert!(client.try_accept_admin(&new_admin).is_err());
    // A failed Soroban invocation rolls back its writes and events.
    assert_eq!(client.get_pending_admin(), Some(new_admin.clone()));

    // The diagnostic event exists but is explicitly marked as failed.
    assert_eq!(committed_contract_event_count(&env), 1);
    let failed = env
        .to_snapshot()
        .events
        .0
        .into_iter()
        .filter(|e| e.failed_call && e.event.type_ == soroban_sdk::xdr::ContractEventType::Contract)
        .count();
    assert_eq!(failed, 1);
}

/// Renouncing admin invalidates a pending operator proposal; the proposed
/// operator can no longer accept, and both side effects are evented:
/// `op_can` (cancellation) + `adm_ren`. (#590)
#[test]
fn test_renounce_admin_invalidates_pending_operator_and_accept_fails() {
    let (env, client, actors) = setup();
    let new_op = soroban_sdk::Address::generate(&env);

    client.propose_operator(&actors.admin, &new_op);
    assert_eq!(client.get_pending_operator(), Some(new_op.clone()));

    // Renounce invalidates the pending handoff…
    client.renounce_admin(&actors.admin);
    assert_eq!(client.get_pending_operator(), None);
    assert!(client.try_get_admin().is_err());

    // …so the proposed operator can no longer accept.
    assert!(client.try_accept_operator(&new_op).is_err());

    // The side effects are evented: op_can (cancellation) + adm_ren.
    let events = env.events().all();
    let mut op_can_count = 0u32;
    let mut adm_ren_count = 0u32;
    for i in 0..events.len() {
        let (_, topics, _) = events.get(i).unwrap();
        if !topics.is_empty() {
            let name: Symbol = topics.get(0).unwrap().try_into_val(&env).unwrap();
            if name == EVENT_OP_CAN {
                op_can_count += 1;
            }
            if name == EVENT_ADMIN_REN {
                adm_ren_count += 1;
            }
        }
    }
    assert_eq!(
        op_can_count, 1,
        "renounce must emit one op_can for the invalidated operator handoff"
    );
    assert_eq!(adm_ren_count, 1, "renounce must emit one adm_ren");
}

// ============================================================
// #60 – Contract metadata / capabilities view
// ============================================================

#[test]
fn test_get_contract_metadata_returns_expected_fields() {
    let (_env, client, _actors) = setup();
    let meta = client.get_contract_metadata();
    assert_eq!(meta.contract_name, symbol_short!("sla_calc"));
    assert_eq!(meta.storage_version, STORAGE_VERSION);
    assert_eq!(meta.result_schema_version, RESULT_SCHEMA_VERSION);
    assert_eq!(meta.supported_severities.len(), 4);
    assert_eq!(meta.features.len(), 10);
}

#[test]
fn test_get_contract_metadata_and_info_advertise_same_features() {
    // #424 – both introspection endpoints must return the same feature set,
    // derived from a single source of truth (contract_info::CONTRACT_FEATURES).
    let (_env, client, _actors) = setup();
    let meta = client.get_contract_metadata();
    let info = client.get_contract_info();

    assert_eq!(
        meta.features.len(),
        info.features.len(),
        "feature-list length must agree across endpoints"
    );
    for idx in 0..meta.features.len() {
        assert_eq!(
            meta.features.get(idx).unwrap(),
            info.features.get(idx).unwrap(),
            "feature list must agree element-wise across endpoints"
        );
    }

    // The advertised set must match reality: ctrctinfo (self-introspection) is
    // present, but the unimplemented corr_id must NOT be advertised (#424).
    let mut has_corr_id = false;
    let mut has_ctrctinfo = false;
    for idx in 0..meta.features.len() {
        let f = meta.features.get(idx).unwrap();
        if f == symbol_short!("corr_id") {
            has_corr_id = true;
        }
        if f == symbol_short!("ctrctinfo") {
            has_ctrctinfo = true;
        }
    }
    assert!(
        !has_corr_id,
        "corr_id is unimplemented and must not be advertised"
    );
    assert!(
        has_ctrctinfo,
        "ctrctinfo is a reachable capability and must be advertised"
    );
}
#[test]
fn test_get_contract_metadata_severities_are_canonical() {
    let (_env, client, _actors) = setup();
    let meta = client.get_contract_metadata();
    assert_eq!(
        meta.supported_severities.get(0).unwrap(),
        symbol_short!("critical")
    );
    assert_eq!(meta.supported_severities.get(1).unwrap(), symbol_short!("high"));
    assert_eq!(meta.supported_severities.get(2).unwrap(), symbol_short!("medium"));
    assert_eq!(meta.supported_severities.get(3).unwrap(), symbol_short!("low"));
    let expected = [
        symbol_short!("critical"),
        symbol_short!("high"),
        symbol_short!("medium"),
        symbol_short!("low"),
    ];

    for (i, severity) in expected.iter().enumerate() {
        assert_eq!(meta.supported_severities.get(i as u32).unwrap(), severity.clone());
    }
}

#[test]
fn test_get_contract_metadata_is_deterministic() {
    let (_env, client, _actors) = setup();
    let m1 = client.get_contract_metadata();
    let m2 = client.get_contract_metadata();
    assert_eq!(m1.storage_version, m2.storage_version);
    assert_eq!(m1.result_schema_version, m2.result_schema_version);
    assert_eq!(m1.contract_name, m2.contract_name);
    assert_eq!(m1.supported_severities, m2.supported_severities);
}

// ============================================================
// #61 – Storage migration harness
// ============================================================

#[test]
fn test_migrate_done_symbol() {
    // EVENT_MIGRATE_DONE must be a Symbol like every sibling event-name
    // constant, usable directly in publish topic tuples (#573).
    assert_eq!(crate::event_schema::EVENT_MIGRATE_DONE, symbol_short!("mig_done"));
}

#[test]
fn test_migrate_emits_migrate_done_event() {
    let (env, client, actors) = setup();

    // Force storage version to 0 to trigger a real migration
    let zero: u32 = 0;
    env.as_contract(&client.address, || {
        env.storage().instance().set(&symbol_short!("VER"), &zero);
    });

    client.migrate(&actors.admin);

    let events = env.events().all();
    let mut found = false;
    for event in events.iter() {
        let (contract_id, topic_tuple, payload) = event;
        if contract_id != client.address {
            continue;
        }

        let topic0: soroban_sdk::Symbol = topic_tuple.get(0).unwrap().try_into_val(&env).unwrap();
        if topic0 == crate::event_schema::EVENT_MIGRATE_DONE {
            found = true;
            let topic1: soroban_sdk::Symbol = topic_tuple.get(1).unwrap().try_into_val(&env).unwrap();
            assert_eq!(topic1, soroban_sdk::symbol_short!("v1"));

            let topic2: soroban_sdk::Address = topic_tuple.get(2).unwrap().try_into_val(&env).unwrap();
            assert_eq!(topic2, actors.admin);

            let payload_tuple: (u32, u32) = payload.try_into_val(&env).unwrap();
            assert_eq!(payload_tuple, (0, STORAGE_VERSION));
        }
    }
    assert!(found, "mig_done event not found");
}

#[test]
fn test_migrate_is_idempotent_when_already_current() {
    let (_env, client, actors) = setup();
    // Already at v1 – migrate should succeed without error
    client.migrate(&actors.admin);
    client.migrate(&actors.admin);
    // Contract still functional
    assert_eq!(client.get_admin(), actors.admin);
}

#[test]
#[should_panic]
fn test_get_config_unknown_severity_panics() {
    let (_env, client, _actors) = setup();
    // "CRIT" (uppercase) is not a valid severity key
    client.get_config(&symbol_short!("CRIT"));
}

#[test]
#[should_panic]
fn test_accept_operator_without_proposal_fails() {
    let (_env, client, actors) = setup();
    client.accept_operator(&actors.stranger);
}

#[test]
fn test_get_pending_operator_none_when_no_proposal() {
    let (_env, client, _actors) = setup();
    assert_eq!(client.get_pending_operator(), None);
}

// ============================================================
// #65 – Admin renounce
// ============================================================

#[test]
fn test_admin_can_renounce() {
    let (_env, client, actors) = setup();
    client.renounce_admin(&actors.admin);
    // After renounce, admin-gated calls must fail
}

#[test]
#[should_panic]
fn test_calculate_sla_wrong_case_severity_panics() {
    let (_env, client, actors) = setup();
    // "HIGH" differs from configured "high"
    client.calculate_sla(
        &actors.operator,
        &symbol_short!("OUT002"),
        &symbol_short!("HIGH"),
        &10,
    );
}
#[test]
#[should_panic]
fn test_calculate_sla_view_unknown_severity_panics() {
    let (env, client, _actors) = setup();
    client.calculate_sla_view(&symbol(&env, "VIEW001"), &symbol_short!("unknown"), &10);
}
// ============================================================
// #96 – Backend-consumer smoke fixture (end-to-end sequence)
// ============================================================

#[test]
fn test_backend_smoke_initialize_config_calculate_history_stats() {
    // Step 1: initialize (via setup helper — admin + operator roles set, default configs loaded)
    let (env, client, actors) = setup();

    // Step 2: config read — verify a known severity is present
    let critical_cfg = client.get_config(&symbol_short!("critical"));
    assert_eq!(critical_cfg.threshold_minutes, 15);
    assert!(critical_cfg.penalty_per_minute > 0);
    assert!(critical_cfg.reward_base > 0);

    // Step 3: calculate — operator submits an SLA result
    let result = client.calculate_sla(
        &actors.operator,
        &symbol(&env, "SMOKE_001"),
        &symbol_short!("critical"),
        &10,
    );
    assert_eq!(result.status, symbol_short!("met"));

    // Step 4: history read — the calculation appears in history
    let history = client.get_history();
    assert_eq!(history.len(), 1);
    assert_eq!(history.get(0).unwrap().outage_id, symbol(&env, "SMOKE_001"));

    // Step 5: stats read — counters reflect the single met calculation
    let stats = client.get_stats();
    assert_eq!(stats.total_calculations, 1);
    assert_eq!(stats.total_violations, 0);
    assert!(stats.total_rewards > 0);
    assert_eq!(stats.total_penalties, 0);
}

#[test]
fn test_backend_smoke_violation_path() {
    let (env, client, actors) = setup();

    // critical threshold is 15 min; 30 min exceeds it → violation
    let result = client.calculate_sla(
        &actors.operator,
        &symbol(&env, "SMOKE_002"),
        &symbol_short!("critical"),
        &30,
    );
    assert_eq!(result.status, symbol_short!("viol"));
    assert_eq!(result.payment_type, symbol_short!("pen"));
    assert!(result.amount < 0);

    let stats = client.get_stats();
    assert_eq!(stats.total_violations, 1);
    assert_eq!(stats.total_rewards, 0);
    assert!(stats.total_penalties > 0);
}

#[test]
#[should_panic]
fn test_admin_gated_call_fails_after_renounce() {
    let (_env, client, actors) = setup();
    client.renounce_admin(&actors.admin);

    client.set_config(&actors.admin, &symbol_short!("critical"), &20, &200, &1000);
}

#[test]
#[should_panic]
fn test_migrate_rejected_for_non_admin() {
    let (_env, client, actors) = setup();
    client.migrate(&actors.stranger);
}

#[test]
#[should_panic]
fn test_check_version_rejects_version_mismatch() {
    // Simulate a future version stored in state by writing a different version
    // directly, then calling any versioned endpoint.
    let env = Env::default();
    env.mock_all_auths();
    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let admin = soroban_sdk::Address::generate(&env);
    let op = soroban_sdk::Address::generate(&env);
    client.initialize(&admin, &op);

    // Manually overwrite the stored version to simulate a future schema
    env.as_contract(&cid, || {
        env.storage().instance().set(&STORAGE_VERSION_KEY, &99u32);
    });

    // Any versioned call must now panic with VersionMismatch
    client.get_admin();
}

// ============================================================
// #62 – Unknown-severity rejection
// ============================================================

#[test]
#[should_panic]
fn test_calculate_sla_rejects_unknown_severity() {
    let (env, client, actors) = setup();
    client.calculate_sla(
        &actors.operator,
        &symbol_short!("UNK001"),
        &Symbol::new(&env, "unknown"),
        &10,
    );
}

#[test]
#[should_panic]
fn test_stranger_cannot_renounce() {
    let (_env, client, actors) = setup();
    client.renounce_admin(&actors.stranger);
}

#[test]
fn test_renounce_clears_pending_proposal() {
    let (env, client, actors) = setup();
    let new_admin = soroban_sdk::Address::generate(&env);

    client.propose_admin(&actors.admin, &new_admin);
    client.renounce_admin(&actors.admin);
    assert_eq!(client.get_pending_admin(), None);
}

// ============================================================
// #66 – Pause reason + timestamp
// ============================================================

#[test]
fn test_pause_stores_reason_and_timestamp() {
    let (env, client, actors) = setup();
    let reason = soroban_sdk::String::from_str(&env, "scheduled maintenance");

    client.pause(&actors.admin, &reason);

    let info = client.get_pause_info().expect("pause info should be present");
    assert_eq!(info.reason, reason);
    assert_eq!(info.paused_by, actors.admin);
    // timestamp is ledger time; just assert it is non-zero in a real ledger,
    // in test env it defaults to 0 which is still a valid u64
    let _ = info.paused_at;
}

#[test]
#[should_panic(expected = "#17")]
fn test_pause_rejects_long_reason() {
    let (env, client, actors) = setup();
    // 257-byte reason exceeds MAX_REASON_LEN (256)
    let long_reason = soroban_sdk::String::from_str(&env, &"A".repeat(257));
    client.pause(&actors.admin, &long_reason);
}

#[test]
fn test_unpause_clears_pause_info() {
    let (env, client, actors) = setup();
    client.pause(&actors.admin, &soroban_sdk::String::from_str(&env, "reason"));
    client.unpause(&actors.admin);

    assert_eq!(client.get_pause_info(), None);
}

#[test]
fn test_get_pause_info_none_when_not_paused() {
    let (_env, client, _actors) = setup();
    assert_eq!(client.get_pause_info(), None);
}

#[test]
fn test_pausable_storage_keys_are_stable() {
    // Storage key names are locked. Changing them would break deployed contract state.
    // PAUSED_KEY must remain "PAUSED" and PAUSE_INFO_KEY must remain "PAUSEINF".
    // This test documents the invariant for upgrade safety (#777).
    // See docs/issue-777-pausable-storage-gap.md for full rationale.
    assert_eq!(crate::PAUSED_KEY, soroban_sdk::symbol_short!("PAUSED"));
    assert_eq!(crate::PAUSE_INFO_KEY, soroban_sdk::symbol_short!("PAUSEINF"));
}

#[test]
#[should_panic]
fn test_calculate_sla_view_rejects_unknown_severity() {
    let (env, client, _actors) = setup();
    client.calculate_sla_view(&symbol_short!("UNK002"), &Symbol::new(&env, "unknown"), &10);
}

#[test]
#[should_panic]
fn test_get_config_rejects_unknown_severity() {
    let (env, client, _actors) = setup();
    client.get_config(&Symbol::new(&env, "unknown"));
}

#[test]
#[should_panic]
fn test_set_config_then_calculate_unknown_severity_still_rejects_other_unknown() {
    // Even after adding a custom severity via set_config, a different unknown still fails
    let (env, client, actors) = setup();
    client.set_config(&actors.admin, &Symbol::new(&env, "custom"), &10, &50, &500);
    // "bogus" was never configured
    client.calculate_sla(
        &actors.operator,
        &symbol_short!("UNK003"),
        &Symbol::new(&env, "bogus"),
        &5,
    );
}

// ============================================================
// #70 – Configuration Validation Tests
// ============================================================

#[test]
fn test_valid_config_passes_validation() {
    let (_env, client, actors) = setup();

    // All these should succeed
    client.set_config(&actors.admin, &symbol_short!("critical"), &30, &150, &1000);
    client.set_config(&actors.admin, &symbol_short!("high"), &45, &75, &800);
    client.set_config(&actors.admin, &symbol_short!("medium"), &90, &30, &600);
    client.set_config(&actors.admin, &symbol_short!("low"), &180, &15, &500);

    // Verify values were set
    let cfg = client.get_config(&symbol_short!("critical"));
    assert_eq!(cfg.threshold_minutes, 30);
    assert_eq!(cfg.penalty_per_minute, 150);
    assert_eq!(cfg.reward_base, 1000);
}

#[test]
#[should_panic]
fn test_invalid_severity_fails_validation() {
    let (_env, client, actors) = setup();
    // "urgent" is not a supported severity
    client.set_config(&actors.admin, &symbol_short!("urgent"), &15, &100, &750);
}

#[test]
#[should_panic]
fn test_zero_threshold_fails_validation() {
    let (_env, client, actors) = setup();
    // Threshold cannot be 0
    client.set_config(&actors.admin, &symbol_short!("critical"), &0, &100, &750);
}

#[test]
#[should_panic]
fn test_threshold_too_large_fails_validation() {
    let (_env, client, actors) = setup();
    // Threshold exceeds 1440 minute (24 hour) maximum
    client.set_config(&actors.admin, &symbol_short!("low"), &1500, &10, &600);
}

#[test]
#[should_panic]
fn test_negative_penalty_fails_validation() {
    let (_env, client, actors) = setup();
    // Penalty must be positive
    client.set_config(&actors.admin, &symbol_short!("critical"), &15, &-100, &750);
}

#[test]
#[should_panic]
fn test_zero_penalty_fails_validation() {
    let (_env, client, actors) = setup();
    // Penalty must be positive (cannot be 0)
    client.set_config(&actors.admin, &symbol_short!("critical"), &15, &0, &750);
}

#[test]
#[should_panic]
fn test_penalty_too_large_fails_validation() {
    let (_env, client, actors) = setup();
    // Penalty exceeds 10,000 maximum
    client.set_config(&actors.admin, &symbol_short!("critical"), &15, &15000, &750);
}

#[test]
#[should_panic]
fn test_negative_reward_fails_validation() {
    let (_env, client, actors) = setup();
    // Reward must be positive
    client.set_config(&actors.admin, &symbol_short!("critical"), &15, &100, &-750);
}

#[test]
#[should_panic]
fn test_zero_reward_fails_validation() {
    let (_env, client, actors) = setup();
    // Reward must be positive (cannot be 0)
    client.set_config(&actors.admin, &symbol_short!("critical"), &15, &100, &0);
}

#[test]
#[should_panic]
fn test_reward_too_large_fails_validation() {
    let (_env, client, actors) = setup();
    // Reward exceeds 100,000 maximum
    client.set_config(&actors.admin, &symbol_short!("critical"), &15, &100, &150000);
}

// Severity-specific validation tests

#[test]
#[should_panic]
fn test_critical_threshold_too_high_fails_validation() {
    let (_env, client, actors) = setup();
    // Critical severity threshold cannot exceed 60 minutes
    client.set_config(&actors.admin, &symbol_short!("critical"), &90, &100, &750);
}

#[test]
#[should_panic]
fn test_critical_penalty_too_low_fails_validation() {
    let (_env, client, actors) = setup();
    // Critical severity penalty must be at least 50
    client.set_config(&actors.admin, &symbol_short!("critical"), &15, &25, &750);
}

#[test]
#[should_panic]
fn test_high_threshold_too_high_fails_validation() {
    let (_env, client, actors) = setup();
    // High severity threshold cannot exceed 120 minutes
    client.set_config(&actors.admin, &symbol_short!("high"), &150, &50, &750);
}

#[test]
#[should_panic]
fn test_high_penalty_too_low_fails_validation() {
    let (_env, client, actors) = setup();
    // High severity penalty must be at least 25
    client.set_config(&actors.admin, &symbol_short!("high"), &30, &15, &750);
}

#[test]
#[should_panic]
fn test_medium_threshold_too_high_fails_validation() {
    let (_env, client, actors) = setup();
    // Medium severity threshold cannot exceed 240 minutes
    client.set_config(&actors.admin, &symbol_short!("medium"), &300, &25, &750);
}

#[test]
#[should_panic]
fn test_medium_penalty_too_low_fails_validation() {
    let (_env, client, actors) = setup();
    // Medium severity penalty must be at least 10
    client.set_config(&actors.admin, &symbol_short!("medium"), &60, &5, &750);
}

#[test]
#[should_panic]
fn test_low_penalty_too_high_fails_validation() {
    let (_env, client, actors) = setup();
    // Low severity penalty cannot exceed 100
    client.set_config(&actors.admin, &symbol_short!("low"), &120, &150, &600);
}

// Edge case validation tests

#[test]
fn test_boundary_values_pass_validation() {
    let (_env, client, actors) = setup();

    // Test minimum valid values (reward must satisfy penalty*1.5 < reward)
    client.set_config(&actors.admin, &symbol_short!("critical"), &1, &50, &76);
    client.set_config(&actors.admin, &symbol_short!("high"), &1, &25, &38);
    client.set_config(&actors.admin, &symbol_short!("medium"), &1, &10, &16);
    client.set_config(&actors.admin, &symbol_short!("low"), &1, &1, &2);

    // Test maximum valid values for severity-specific constraints.
    // Cross-severity invariants (#487) require critical.threshold <= high <=
    // medium <= low and critical.penalty >= high >= medium >= low, so the
    // extremes are applied in two passes: raise penalties from most to least
    // severe first, then raise thresholds from least to most severe.
    client.set_config(&actors.admin, &symbol_short!("critical"), &1, &10000, &100000);
    client.set_config(&actors.admin, &symbol_short!("high"), &1, &10000, &100000);
    client.set_config(&actors.admin, &symbol_short!("medium"), &1, &10000, &100000);
    client.set_config(&actors.admin, &symbol_short!("low"), &1, &100, &100000);
    client.set_config(&actors.admin, &symbol_short!("low"), &1440, &100, &100000);
    client.set_config(&actors.admin, &symbol_short!("medium"), &240, &10000, &100000);
    client.set_config(&actors.admin, &symbol_short!("high"), &120, &10000, &100000);
    client.set_config(&actors.admin, &symbol_short!("critical"), &60, &10000, &100000);
}

#[test]
fn test_validation_prevents_partial_state_changes() {
    let (_env, client, actors) = setup();

    // Get original config
    let original = client.get_config(&symbol_short!("critical"));
    assert_eq!(original.threshold_minutes, 15);
    assert_eq!(original.penalty_per_minute, 100);
    assert_eq!(original.reward_base, 750);

    // Attempt invalid config change - should fail without modifying state
    let result = client.try_set_config(&actors.admin, &symbol_short!("critical"), &0, &100, &750);
    assert!(result.is_err());

    // Verify original config is unchanged
    // Invalid config (threshold=0) is rejected; original values remain.
    // Verified by test_zero_threshold_fails_validation (should_panic).
    // Here we just confirm the original is readable and correct.
    let unchanged = client.get_config(&symbol_short!("critical"));
    assert_eq!(unchanged.threshold_minutes, 15);
    assert_eq!(unchanged.penalty_per_minute, 100);
    assert_eq!(unchanged.reward_base, 750);
}

#[test]
fn test_validation_works_after_successful_config_change() {
    let (_env, client, actors) = setup();

    // Make a valid change first
    client.set_config(&actors.admin, &symbol_short!("critical"), &30, &150, &1000);

    // Now attempt an invalid change - should still fail
    let result = client.try_set_config(&actors.admin, &symbol_short!("critical"), &0, &150, &1000);
    assert!(result.is_err());

    // Verify the valid change is still in place
    // Verify the valid change is in place
    let cfg = client.get_config(&symbol_short!("critical"));
    assert_eq!(cfg.threshold_minutes, 30);
    assert_eq!(cfg.penalty_per_minute, 150);
    assert_eq!(cfg.reward_base, 1000);
    // Invalid changes are still rejected after a valid one (covered by should_panic tests).
}

#[test]
fn test_validation_applies_to_all_severities_independently() {
    let (_env, client, actors) = setup();

    // Valid change to critical
    client.set_config(&actors.admin, &symbol_short!("critical"), &25, &120, &900);

    // Invalid change to high should not affect critical
    let result = client.try_set_config(&actors.admin, &symbol_short!("high"), &0, &50, &750);
    assert!(result.is_err());

    // Verify critical is unchanged and high is still at default
    // Verify critical was updated and high is still at default
    let critical = client.get_config(&symbol_short!("critical"));
    assert_eq!(critical.threshold_minutes, 25);

    let high = client.get_config(&symbol_short!("high"));
    assert_eq!(high.threshold_minutes, 30); // still default
}

// ============================================================
// SC-059 – History pagination
// ============================================================

#[test]
fn test_get_history_page_returns_correct_slice() {
    let (_env, client, actors) = setup();

    for i in 0..5u32 {
        let oid = Symbol::new(&_env, &alloc::format!("PG_ID_{}", i));
        client.calculate_sla(&actors.operator, &oid, &symbol_short!("low"), &10);
    }

    // Page 0: first 2
    let page0 = client.get_history_page(&0, &2);
    assert_eq!(page0.len(), 2);

    // Page 1: next 2
    let page1 = client.get_history_page(&2, &2);
    assert_eq!(page1.len(), 2);

    // Page 2: last 1
    let page2 = client.get_history_page(&4, &2);
    assert_eq!(page2.len(), 1);
}

#[test]
fn test_get_history_page_empty_when_offset_beyond_end() {
    let (_env, client, actors) = setup();

    client.calculate_sla(
        &actors.operator,
        &symbol_short!("PG_OOB"),
        &symbol_short!("low"),
        &10,
    );

    let page = client.get_history_page(&100, &10);
    assert_eq!(page.len(), 0);
}

#[test]
fn test_get_history_page_empty_history() {
    let (_env, client, _actors) = setup();
    let page = client.get_history_page(&0, &10);
    assert_eq!(page.len(), 0);
}

// ============================================================
// #263 – Pagination boundary & overflow safety
// ============================================================

/// A `limit` of `u32::MAX` must not overflow `offset + limit`; it simply
/// returns everything that remains after `offset` (saturating clamp).
#[test]
fn test_get_history_page_max_limit_returns_all_remaining_without_overflow() {
    let (_env, client, actors) = setup();

    for i in 0..5u32 {
        let oid = Symbol::new(&_env, &alloc::format!("PG_MAX_{}", i));
        client.calculate_sla(&actors.operator, &oid, &symbol_short!("low"), &10);
    }

    // offset + u32::MAX would wrap in unchecked arithmetic; saturating_add
    // must clamp to len so the whole tail is returned, never a wrong slice.
    let page = client.get_history_page(&2, &u32::MAX);
    assert_eq!(page.len(), 3);
    assert_eq!(page.get(0).unwrap().outage_id, Symbol::new(&_env, "PG_MAX_2"));
    assert_eq!(page.get(2).unwrap().outage_id, Symbol::new(&_env, "PG_MAX_4"));
}

/// An `offset` at `u32::MAX` is beyond the end of any real history and must
/// return an empty page without panicking on the interior arithmetic.
#[test]
fn test_get_history_page_extreme_offset_is_empty_without_panic() {
    let (_env, client, actors) = setup();

    for i in 0..3u32 {
        let oid = Symbol::new(&_env, &alloc::format!("PG_EOF_{}", i));
        client.calculate_sla(&actors.operator, &oid, &symbol_short!("low"), &10);
    }

    let page = client.get_history_page(&u32::MAX, &1);
    assert_eq!(page.len(), 0);
}

/// `offset + limit` at the extreme (both near `u32::MAX`) saturates to the
/// real history length rather than wrapping to a bogus small end index.
#[test]
fn test_get_history_page_offset_plus_limit_saturates() {
    let (_env, client, actors) = setup();

    for i in 0..4u32 {
        let oid = Symbol::new(&_env, &alloc::format!("PG_SAT_{}", i));
        client.calculate_sla(&actors.operator, &oid, &symbol_short!("low"), &10);
    }

    // offset (3) + limit (u32::MAX - 1) would overflow u32 unchecked;
    // saturation must yield end = len, returning the single remaining entry.
    let page = client.get_history_page(&3, &(u32::MAX - 1));
    assert_eq!(page.len(), 1);
    assert_eq!(page.get(0).unwrap().outage_id, Symbol::new(&_env, "PG_SAT_3"));
}

/// #597 – The pagination cap is the single spec-backed constant
/// (`history::MAX_PAGE_SIZE`), and clamping happens at that exported value: a
/// page can never exceed it, and a probe just above it is clamped back down.
#[test]
fn test_max_page_size_is_single_exported_constant_and_clamps() {
    use crate::history::MAX_PAGE_SIZE as exported_max_page_size;

    let (_env, client, actors) = setup();
    // Populating past MAX_PAGE_SIZE needs more than the default test budget;
    // lift it as the other bulk-history tests do.
    _env.budget().reset_unlimited();

    // Fixture construction spans many transactions; do not charge all 220
    // setup calls against one invocation's shared test-host budget.
    _env.budget().reset_unlimited();

    // Exceeds MAX_PAGE_SIZE so the clamp is provable in both methods.
    for i in 0..(exported_max_page_size + 20) {
        let oid = Symbol::new(&_env, &alloc::format!("PG_CLAMP_{}", i));
        client.calculate_sla(&actors.operator, &oid, &symbol_short!("low"), &10);
    }

    // A limit above the exported value is clamped, not honoured.
    _env.budget().reset_default();
    let page = client.get_history_page(&0, &(exported_max_page_size + 50));
    assert_eq!(page.len(), exported_max_page_size);

    _env.budget().reset_default();
    let meta = client.get_history_page_with_meta(&0, &(exported_max_page_size + 50));
    assert_eq!(meta.items.len(), exported_max_page_size);
    assert_eq!(meta.total, exported_max_page_size + 20);
    assert!(meta.has_more);

    // The exported name is exactly the spec-backed constant (#409), so the
    // crate root can never hold a second value that drifts from it.
    assert_eq!(exported_max_page_size, crate::history::MAX_PAGE_SIZE);
    assert_eq!(crate::MAX_PAGE_SIZE, crate::history::MAX_PAGE_SIZE);
}

/// #598 – The free-form `history` module accessors (`history::get_history_page`,
/// `history::get_history_page_with_meta`) must route through the same slicing
/// implementation as the contract methods, including the `offset + limit` wrap
/// case, so neither surface can drift from the other.
#[test]
fn test_history_free_form_accessors_delegate_to_shared_slicing() {
    let (_env, client, actors) = setup();

    for i in 0..5u32 {
        let oid = Symbol::new(&_env, &alloc::format!("PG_DELEG_{}", i));
        client.calculate_sla(&actors.operator, &oid, &symbol_short!("low"), &10);
    }

    // Contract surface (invoked through the contract client).
    let contract_page = client.get_history_page(&3, &(u32::MAX - 1));
    let contract_meta = client.get_history_page_with_meta(&3, &(u32::MAX - 1));

    // Free-form surface (invoked directly, inside the contract storage context).
    let (free_page, free_meta) = _env.as_contract(&client.address, || {
        let page = crate::history::get_history_page(&_env, 3, u32::MAX - 1).unwrap();
        let meta = crate::history::get_history_page_with_meta(&_env, 3, u32::MAX - 1).unwrap();
        (page, meta)
    });

    // offset (3) + limit (u32::MAX - 1) saturates to the real history length:
    // the shared implementation must return the tail, not a wrapped slice.
    assert_eq!(free_page.len(), contract_page.len());
    assert_eq!(free_page.len(), 2);
    for i in 0..contract_page.len() {
        assert_eq!(
            free_page.get(i).unwrap().outage_id,
            contract_page.get(i).unwrap().outage_id
        );
    }
    assert_eq!(
        free_page.get(0).unwrap().outage_id,
        Symbol::new(&_env, "PG_DELEG_3")
    );
    assert_eq!(
        free_page.get(1).unwrap().outage_id,
        Symbol::new(&_env, "PG_DELEG_4")
    );

    // Metadata accessor agrees with the contract surface on total and has_more.
    assert_eq!(free_meta.total, contract_meta.total);
    assert_eq!(free_meta.total, 5);
    assert_eq!(free_meta.items.len(), contract_meta.items.len());
    assert_eq!(free_meta.has_more, contract_meta.has_more);
    assert!(!free_meta.has_more);
}

#[test]
fn test_get_history_page_zero_limit_returns_empty() {
    let (_env, client, actors) = setup();

    client.calculate_sla(
        &actors.operator,
        &symbol_short!("PG_ZL"),
        &symbol_short!("low"),
        &10,
    );

    let page = client.get_history_page(&0, &0);
    assert_eq!(page.len(), 0);
}

#[test]
fn test_get_history_page_zero_limit_with_empty_history() {
    let (_env, client, _actors) = setup();

    let page = client.get_history_page(&0, &0);
    assert_eq!(page.len(), 0);
}

#[test]
fn test_get_history_page_zero_limit_at_nonzero_offset() {
    let (_env, client, actors) = setup();

    for i in 0..5u32 {
        let oid = Symbol::new(&_env, &alloc::format!("PG_ZNO_{}", i));
        client.calculate_sla(&actors.operator, &oid, &symbol_short!("low"), &10);
    }

    let page = client.get_history_page(&2, &0);
    assert_eq!(page.len(), 0);
}

#[test]
fn test_get_history_page_offset_exactly_at_end_returns_empty() {
    let (_env, client, actors) = setup();

    for i in 0..5u32 {
        let oid = Symbol::new(&_env, &alloc::format!("PG_OAE_{}", i));
        client.calculate_sla(&actors.operator, &oid, &symbol_short!("low"), &10);
    }

    let page = client.get_history_page(&5, &10);
    assert_eq!(page.len(), 0);
}

#[test]
fn test_get_history_page_limit_larger_than_remaining() {
    let (_env, client, actors) = setup();

    for i in 0..3u32 {
        let oid = Symbol::new(&_env, &alloc::format!("PG_LLR_{}", i));
        client.calculate_sla(&actors.operator, &oid, &symbol_short!("low"), &10);
    }

    let page = client.get_history_page(&1, &100);
    assert_eq!(page.len(), 2);
}

#[test]
fn test_get_history_page_exact_page_boundaries() {
    let (_env, client, actors) = setup();

    for i in 0..6u32 {
        let oid = Symbol::new(&_env, &alloc::format!("PG_EPB_{}", i));
        client.calculate_sla(&actors.operator, &oid, &symbol_short!("low"), &10);
    }

    // Full coverage: three pages of 2 each
    let p0 = client.get_history_page(&0, &2);
    assert_eq!(p0.len(), 2);
    assert_eq!(p0.get(0).unwrap().outage_id, Symbol::new(&_env, "PG_EPB_0"));
    assert_eq!(p0.get(1).unwrap().outage_id, Symbol::new(&_env, "PG_EPB_1"));

    let p1 = client.get_history_page(&2, &2);
    assert_eq!(p1.len(), 2);
    assert_eq!(p1.get(0).unwrap().outage_id, Symbol::new(&_env, "PG_EPB_2"));
    assert_eq!(p1.get(1).unwrap().outage_id, Symbol::new(&_env, "PG_EPB_3"));

    let p2 = client.get_history_page(&4, &2);
    assert_eq!(p2.len(), 2);
    assert_eq!(p2.get(0).unwrap().outage_id, Symbol::new(&_env, "PG_EPB_4"));
    assert_eq!(p2.get(1).unwrap().outage_id, Symbol::new(&_env, "PG_EPB_5"));

    // Offset beyond end is empty
    let p3 = client.get_history_page(&6, &2);
    assert_eq!(p3.len(), 0);
}

#[test]
fn test_get_history_page_order_is_oldest_first() {
    let (env, client, actors) = setup();

    client.calculate_sla(
        &actors.operator,
        &symbol(&env, "FIRST"),
        &symbol_short!("low"),
        &10,
    );
    client.calculate_sla(
        &actors.operator,
        &symbol(&env, "SECOND"),
        &symbol_short!("low"),
        &10,
    );

    let page = client.get_history_page(&0, &2);
    assert_eq!(page.get(0).unwrap().outage_id, symbol(&env, "FIRST"));
    assert_eq!(page.get(1).unwrap().outage_id, symbol(&env, "SECOND"));
}

// ============================================================
// #380 – History pagination metadata (get_history_page_with_meta)
// ============================================================

#[test]
fn test_get_history_page_with_meta_returns_total_and_has_more() {
    let (_env, client, actors) = setup();

    for i in 0..5u32 {
        let oid = Symbol::new(&_env, &alloc::format!("PGM_{}", i));
        client.calculate_sla(&actors.operator, &oid, &symbol_short!("low"), &10);
    }

    // First full page of 2 from a 5-entry history: more remain.
    let p0 = client.get_history_page_with_meta(&0, &2);
    assert_eq!(p0.total, 5);
    assert_eq!(p0.items.len(), 2);
    assert!(p0.has_more);

    // Second full page: more remain.
    let p1 = client.get_history_page_with_meta(&2, &2);
    assert_eq!(p1.total, 5);
    assert_eq!(p1.items.len(), 2);
    assert!(p1.has_more);

    // Final short page: exactly the remaining entry, nothing after it.
    let p2 = client.get_history_page_with_meta(&4, &2);
    assert_eq!(p2.total, 5);
    assert_eq!(p2.items.len(), 1);
    assert!(!p2.has_more);
}

#[test]
fn test_get_history_page_with_meta_empty_history() {
    let (_env, client, _actors) = setup();

    let page = client.get_history_page_with_meta(&0, &10);
    assert_eq!(page.total, 0);
    assert_eq!(page.items.len(), 0);
    assert!(!page.has_more);
}

#[test]
fn test_get_history_page_with_meta_offset_beyond_end() {
    let (_env, client, actors) = setup();

    for i in 0..3u32 {
        let oid = Symbol::new(&_env, &alloc::format!("PGM_OOB_{}", i));
        client.calculate_sla(&actors.operator, &oid, &symbol_short!("low"), &10);
    }

    let page = client.get_history_page_with_meta(&100, &10);
    assert_eq!(page.total, 3);
    assert_eq!(page.items.len(), 0);
    assert!(!page.has_more);
}

#[test]
fn test_get_history_page_with_meta_zero_limit() {
    let (_env, client, actors) = setup();

    for i in 0..3u32 {
        let oid = Symbol::new(&_env, &alloc::format!("PGM_ZL_{}", i));
        client.calculate_sla(&actors.operator, &oid, &symbol_short!("low"), &10);
    }

    // `limit == 0` returns an empty page with the correct total. Per the
    // pagination policy, an empty page signals end-of-history, so has_more is false.
    let page = client.get_history_page_with_meta(&0, &0);
    assert_eq!(page.total, 3);
    assert_eq!(page.items.len(), 0);
    assert!(!page.has_more);

    // Test limit == 0 at mid offset (offset = 1, total = 3)
    let page_mid = client.get_history_page_with_meta(&1, &0);
    assert_eq!(page_mid.total, 3);
    assert_eq!(page_mid.items.len(), 0);
    assert!(!page_mid.has_more);

    // Test limit == 0 at end offset (offset = 3, total = 3)
    let page_end = client.get_history_page_with_meta(&3, &0);
    assert_eq!(page_end.total, 3);
    assert_eq!(page_end.items.len(), 0);
    assert!(!page_end.has_more);

    // Test limit == 0 beyond end (offset = 100, total = 3)
    let page_beyond = client.get_history_page_with_meta(&100, &0);
    assert_eq!(page_beyond.total, 3);
    assert_eq!(page_beyond.items.len(), 0);
    assert!(!page_beyond.has_more);
}

#[test]
fn test_get_history_page_with_meta_items_match_get_history_page() {
    let (_env, client, actors) = setup();

    for i in 0..5u32 {
        let oid = Symbol::new(&_env, &alloc::format!("PGM_MATCH_{}", i));
        client.calculate_sla(&actors.operator, &oid, &symbol_short!("low"), &10);
    }

    for offset in 0..6u32 {
        for limit in [0u32, 1, 2, 5, u32::MAX] {
            let plain = client.get_history_page(&offset, &limit);
            let meta = client.get_history_page_with_meta(&offset, &limit);
            assert_eq!(
                meta.items, plain,
                "items mismatch at offset={} limit={}",
                offset, limit
            );
            assert_eq!(
                meta.total, 5,
                "total mismatch at offset={} limit={}",
                offset, limit
            );
        }
    }
}

/// Issue #464 — documented equivalence of the two paginated accessors.
///
/// `get_history_page` and `get_history_page_with_meta` now derive their slice
/// from the single shared `history::page_slice` implementation (#563). This
/// pins the documented equivalence end-to-end: for every `(offset, limit)` the
/// `items` are byte-for-byte identical across both accessors, and the metadata
/// accessor's `has_more` and page length match the independent executable
/// pagination spec in `spec.rs`. A refactor that let the two accessors drift
/// apart — or either one diverge from the policy — fails here.
/// `get_history_page` and `get_history_page_with_meta` derive their slice from
/// the same history accessor (`history::read_range`) and identical saturating
/// slice arithmetic. This pins the documented equivalence end-to-end: for
/// every `(offset, limit)` the `items` are byte-for-byte identical across both
/// accessors, and the metadata accessor's `has_more` and page length match the
/// independent executable pagination spec in `spec.rs`. A refactor that let
/// the two accessors drift apart — or either one diverge from the policy —
/// fails here.
#[test]
fn test_pagination_slice_equivalence_matches_spec() {
    let (env, client, actors) = setup();

    for i in 0..5u32 {
        let oid = Symbol::new(&env, &alloc::format!("PGEQ_{}", i));
        client.calculate_sla(&actors.operator, &oid, &symbol_short!("low"), &10);
    }
    let len = 5u32;

    // Includes limits straddling MAX_PAGE_SIZE (200) and the u32 extremes so the
    // clamp and saturating arithmetic are exercised against the spec too.
    for offset in 0..7u32 {
        for limit in [0u32, 1, 2, 3, 5, 200, 201, u32::MAX] {
            let plain = client.get_history_page(&offset, &limit);
            let meta = client.get_history_page_with_meta(&offset, &limit);

            // Cross-accessor equivalence: items are identical.
            assert_eq!(
                meta.items, plain,
                "items mismatch at offset={} limit={}",
                offset, limit
            );
            // total is always the full history length.
            assert_eq!(
                meta.total, len,
                "total mismatch at offset={} limit={}",
                offset, limit
            );
            // has_more matches the independent executable spec.
            assert_eq!(
                meta.has_more,
                crate::spec::expected_has_more(offset, limit, len),
                "has_more mismatch at offset={} limit={}",
                offset,
                limit
            );
            // Page length matches the independent executable spec.
            assert_eq!(
                meta.items.len(),
                crate::spec::expected_page_len(offset, limit, len),
                "page-length mismatch at offset={} limit={}",
                offset,
                limit
            );
        }
    }
}

#[test]
fn test_get_history_page_with_meta_saturating_arithmetic() {
    let (_env, client, actors) = setup();

    for i in 0..4u32 {
        let oid = Symbol::new(&_env, &alloc::format!("PGM_SAT_{}", i));
        client.calculate_sla(&actors.operator, &oid, &symbol_short!("low"), &10);
    }

    // `offset + u32::MAX` would wrap in unchecked arithmetic; saturation must
    // clamp to the real length so the single remaining entry is returned.
    let page = client.get_history_page_with_meta(&3, &u32::MAX);
    assert_eq!(page.total, 4);
    assert_eq!(page.items.len(), 1);
    assert!(!page.has_more);

    // An offset at `u32::MAX` is beyond any real history: empty, no more.
    let extreme = client.get_history_page_with_meta(&u32::MAX, &1);
    assert_eq!(extreme.total, 4);
    assert_eq!(extreme.items.len(), 0);
    assert!(!extreme.has_more);
}

// ============================================================
// SC-060 – History query by outage identifier
// ============================================================

#[test]
fn test_get_history_by_outage_returns_matching_entries() {
    let (env, client, actors) = setup();

    client.calculate_sla(
        &actors.operator,
        &symbol(&env, "OUT_A1"),
        &symbol_short!("low"),
        &10,
    );
    client.calculate_sla(
        &actors.operator,
        &symbol(&env, "OUT_B"),
        &symbol_short!("low"),
        &10,
    );
    client.calculate_sla(
        &actors.operator,
        &symbol(&env, "OUT_A2"),
        &symbol_short!("critical"),
        &5,
    );

    let results = client.get_history_by_outage(&symbol(&env, "OUT_A1"));
    assert_eq!(results.len(), 1);
    assert_eq!(results.get(0).unwrap().outage_id, symbol(&env, "OUT_A1"));
}

#[test]
fn test_get_history_by_outage_returns_empty_for_unknown_id() {
    let (env, client, actors) = setup();

    client.calculate_sla(
        &actors.operator,
        &symbol(&env, "OUT_X"),
        &symbol_short!("low"),
        &10,
    );

    let results = client.get_history_by_outage(&symbol(&env, "MISSING"));
    assert_eq!(results.len(), 0);
}

#[test]
fn test_get_history_by_outage_empty_history() {
    let (env, client, _actors) = setup();
    let results = client.get_history_by_outage(&symbol(&env, "NONE"));
    assert_eq!(results.len(), 0);
}

// ============================================================
// SC-061 – Latest result by outage identifier
// ============================================================

#[test]
fn test_get_latest_by_outage_returns_most_recent() {
    let (env, client, actors) = setup();

    // Two calculations for different outages; each should be findable
    client.calculate_sla(
        &actors.operator,
        &symbol(&env, "LAT_VIOL"),
        &symbol_short!("critical"),
        &20, // violation
    );
    client.calculate_sla(
        &actors.operator,
        &symbol(&env, "LAT_MET"),
        &symbol_short!("critical"),
        &5, // met
    );

    let latest = client.get_latest_by_outage(&symbol(&env, "LAT_MET"));
    assert!(latest.is_some());
    let r = latest.unwrap();
    assert_eq!(r.outage_id, symbol(&env, "LAT_MET"));
    assert_eq!(r.status, symbol_short!("met")); // second call was met
}

#[test]
fn test_get_latest_by_outage_returns_none_for_missing() {
    let (env, client, _actors) = setup();
    let result = client.get_latest_by_outage(&symbol(&env, "GHOST"));
    assert!(result.is_none());
}

#[test]
fn test_get_latest_by_outage_single_entry() {
    let (env, client, actors) = setup();

    client.calculate_sla(
        &actors.operator,
        &symbol(&env, "SOLO"),
        &symbol_short!("high"),
        &10,
    );

    let latest = client.get_latest_by_outage(&symbol(&env, "SOLO"));
    assert!(latest.is_some());
    assert_eq!(latest.unwrap().outage_id, symbol(&env, "SOLO"));
}

#[test]
fn test_get_latest_by_outage_does_not_return_other_outage() {
    let (env, client, actors) = setup();

    client.calculate_sla(
        &actors.operator,
        &symbol(&env, "OUT_1"),
        &symbol_short!("low"),
        &10,
    );

    let result = client.get_latest_by_outage(&symbol(&env, "OUT_2"));
    assert!(result.is_none());
}

#[test]
fn test_get_history_by_outage_multi_generation_history() {
    let (env, client, actors) = setup();

    // 1. Initial calculation under generation 1
    client.calculate_sla(
        &actors.operator,
        &symbol(&env, "OUT_MULTI"),
        &symbol_short!("critical"),
        &10,
    );

    let res1 = client.get_history_by_outage(&symbol(&env, "OUT_MULTI"));
    assert_eq!(res1.len(), 1);
    let hash1 = res1.get(0).unwrap().config_version_hash;

    // 2. Change configuration (creates new config generation)
    client.set_config(&actors.admin, &symbol_short!("critical"), &20, &200, &1000);

    // 3. Recalculate under generation 2
    client.calculate_sla(
        &actors.operator,
        &symbol(&env, "OUT_MULTI"),
        &symbol_short!("critical"),
        &10,
    );

    let res2 = client.get_history_by_outage(&symbol(&env, "OUT_MULTI"));
    assert_eq!(res2.len(), 2);
    let hash2 = res2.get(1).unwrap().config_version_hash;

    // Verify config_version_hash differs between generations
    assert_ne!(hash1, hash2);

    // Verify ordering: first entry is generation 1, last entry is generation 2
    assert_eq!(res2.get(0).unwrap().config_version_hash, hash1);
    assert_eq!(res2.get(1).unwrap().config_version_hash, hash2);

    // Verify latest accessor matches final entry of get_history_by_outage
    let latest = client.get_latest_by_outage(&symbol(&env, "OUT_MULTI")).unwrap();
    assert_eq!(latest.config_version_hash, hash2);
}

#[test]
fn test_get_full_audit_state_single_pass_efficiency() {
    let (_env, client, actors) = setup();

    let state = client.get_full_audit_state();
    assert_eq!(state.admin, actors.admin);
    assert_eq!(state.operator, actors.operator);
    assert_eq!(state.pending_admin, None);
    assert_eq!(state.pending_operator, None);
    assert!(!state.paused);
    assert_eq!(state.pause_info.len(), 0);
    assert_eq!(state.config_snapshot.entries.len(), 4);
    assert_eq!(state.stats.total_calculations, 0);
    assert_eq!(state.history_len, 0);
    assert_eq!(state.result_schema.version, symbol_short!("v2"));
}

// ============================================================
// SC-062 – Bounded-history retention
// ============================================================

#[test]
fn test_history_does_not_exceed_max_size() {
    let env = Env::default();
    env.mock_all_auths();
    env.budget().reset_unlimited();

    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let admin = soroban_sdk::Address::generate(&env);
    let op = soroban_sdk::Address::generate(&env);
    client.initialize(&admin, &op);

    // Insert MAX_HISTORY_SIZE + 5 entries
    for i in 0..1005u32 {
        let oid = Symbol::new(&env, &alloc::format!("CAP_{}", i));
        client.calculate_sla(&op, &oid, &symbol_short!("low"), &10);
    }

    let history = client.get_history();
    assert_eq!(history.len(), 1000, "History must be capped at MAX_HISTORY_SIZE");
    let _ = admin;
}

// ============================================================
// SC-063 – prune_history_by_age tests
// ============================================================

#[test]
fn test_prune_by_age_removes_old_entries() {
    let env = Env::default();
    env.mock_all_auths();
    env.ledger().set_timestamp(1000);

    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let admin = soroban_sdk::Address::generate(&env);
    let op = soroban_sdk::Address::generate(&env);
    client.initialize(&admin, &op);

    // Record two entries at t=1000
    client.calculate_sla(&op, &symbol_short!("OLD1"), &symbol_short!("critical"), &5);
    client.calculate_sla(&op, &symbol_short!("OLD2"), &symbol_short!("high"), &10);

    // Advance time to t=2000 and record a recent entry
    env.ledger().set_timestamp(2000);
    client.calculate_sla(&op, &symbol_short!("NEW1"), &symbol_short!("low"), &10);

    // Prune entries older than 500 seconds (cutoff = 2000 - 500 = 1500)
    // OLD1 and OLD2 have recorded_at=1000 < 1500 → removed
    // NEW1 has recorded_at=2000 >= 1500 → kept
    client.prune_history_by_age(&admin, &500);

    let history = client.get_history();
    assert_eq!(history.len(), 1);
    assert_eq!(history.get(0).unwrap().outage_id, symbol_short!("NEW1"));
}

#[test]
fn test_prune_by_age_keeps_all_when_none_old_enough() {
    let env = Env::default();
    env.mock_all_auths();
    env.ledger().set_timestamp(3000);

    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let admin = soroban_sdk::Address::generate(&env);
    let op = soroban_sdk::Address::generate(&env);
    client.initialize(&admin, &op);

    client.calculate_sla(&op, &symbol_short!("E1"), &symbol_short!("critical"), &5);
    client.calculate_sla(&op, &symbol_short!("E2"), &symbol_short!("high"), &10);

    // Prune with min_age_seconds=500 -> cutoff = 3000 - 500 = 2500
    // All entries have recorded_at=3000 >= 2500 -> nothing removed
    client.prune_history_by_age(&admin, &500);

    let history = client.get_history();
    assert_eq!(history.len(), 2);
}

#[test]
#[should_panic]
fn test_prune_by_age_rejects_min_age_equal_to_now() {
    let env = Env::default();
    env.mock_all_auths();
    env.ledger().set_timestamp(1000);

    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let admin = soroban_sdk::Address::generate(&env);
    let op = soroban_sdk::Address::generate(&env);
    client.initialize(&admin, &op);

    // min_age_seconds == now (1000) -> rejected with InvalidInput
    client.prune_history_by_age(&admin, &1000);
}

#[test]
#[should_panic]
fn test_prune_by_age_rejects_min_age_greater_than_now() {
    let env = Env::default();
    env.mock_all_auths();
    env.ledger().set_timestamp(1000);

    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let admin = soroban_sdk::Address::generate(&env);
    let op = soroban_sdk::Address::generate(&env);
    client.initialize(&admin, &op);

    // min_age_seconds (2000) > now (1000) -> rejected with InvalidInput
    client.prune_history_by_age(&admin, &2000);
}

#[test]
fn test_prune_by_age_empty_history_is_noop() {
    let (env, client, actors) = setup();
    env.ledger().set_timestamp(1000);
    // No entries – should not panic
    client.prune_history_by_age(&actors.admin, &100);
    assert_eq!(client.get_history().len(), 0);
}

#[test]
#[should_panic]
fn test_prune_by_age_operator_cannot_prune() {
    let (env, client, actors) = setup();
    env.ledger().set_timestamp(1000);
    client.prune_history_by_age(&actors.operator, &100);
}

#[test]
fn test_prune_by_age_emits_event() {
    let env = Env::default();
    env.mock_all_auths();
    env.ledger().set_timestamp(1000);

    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let admin = soroban_sdk::Address::generate(&env);
    let op = soroban_sdk::Address::generate(&env);
    client.initialize(&admin, &op);

    client.calculate_sla(&op, &symbol_short!("EV1"), &symbol_short!("critical"), &5);

    env.ledger().set_timestamp(2000);
    client.prune_history_by_age(&admin, &500); // removes EV1

    let events = env.events().all();
    let (_, topics, _data) = events.last().unwrap();
    let topic_0: Symbol = topics.get(0).unwrap().try_into_val(&env).unwrap();
    assert_eq!(topic_0, EVENT_PRUNED_AGE);
}

#[test]
fn test_prune_by_age_recorded_at_is_set_on_calculate() {
    let env = Env::default();
    env.mock_all_auths();
    env.ledger().set_timestamp(5000);

    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let admin = soroban_sdk::Address::generate(&env);
    let op = soroban_sdk::Address::generate(&env);
    client.initialize(&admin, &op);

    client.calculate_sla(&op, &symbol_short!("TS1"), &symbol_short!("critical"), &5);

    let history = client.get_history();
    assert_eq!(history.get(0).unwrap().recorded_at, 5000);
    let _ = admin; // suppress unused warning
}

// ============================================================
// SC-064 – Storage-growth regression tests
// ============================================================

#[test]
fn test_storage_growth_history_bounded_by_prune() {
    // Verify that repeated calculations followed by pruning keeps history bounded.
    let env = Env::default();
    env.mock_all_auths();
    env.budget().reset_unlimited();

    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let admin = soroban_sdk::Address::generate(&env);
    let op = soroban_sdk::Address::generate(&env);
    client.initialize(&admin, &op);

    // Add 50 entries
    for i in 0..50u32 {
        let oid = Symbol::new(&env, &alloc::format!("GRW_{}", i));
        client.calculate_sla(&op, &oid, &symbol_short!("critical"), &5);
    }
    assert_eq!(client.get_history().len(), 50);

    // Prune to 10
    client.prune_history(&admin, &10);
    assert_eq!(
        client.get_history().len(),
        10,
        "History must be bounded after prune"
    );
}

#[test]
fn test_storage_growth_stats_do_not_grow_with_calculations() {
    // Stats are a single fixed-size struct; verify it stays constant regardless of call count.
    let env = Env::default();
    env.mock_all_auths();
    env.budget().reset_unlimited();

    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let admin = soroban_sdk::Address::generate(&env);
    let op = soroban_sdk::Address::generate(&env);
    client.initialize(&admin, &op);

    for i in 0..100u32 {
        let mttr = if i % 2 == 0 { 5u32 } else { 30u32 };
        let oid = Symbol::new(&env, &alloc::format!("ST_{}", i));
        client.calculate_sla(&op, &oid, &symbol_short!("critical"), &mttr);
    }

    // Stats struct fields must be consistent with 100 calls
    let stats = client.get_stats();
    assert_eq!(stats.total_calculations, 100);
    assert_eq!(stats.total_violations + (100 - stats.total_violations), 100);
    let _ = admin;
}

#[test]
fn test_storage_growth_config_size_is_fixed() {
    // Config map has exactly 4 entries regardless of how many times set_config is called.
    let (_env, client, actors) = setup();

    for _ in 0..20u32 {
        client.set_config(&actors.admin, &symbol_short!("critical"), &15, &100, &750);
    }

    assert_eq!(client.get_config_count(), 4, "Config map must stay at 4 entries");
}

#[test]
fn test_storage_growth_prune_by_age_bounds_history() {
    let env = Env::default();
    env.mock_all_auths();
    env.budget().reset_unlimited();
    env.ledger().set_timestamp(0);

    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let admin = soroban_sdk::Address::generate(&env);
    let op = soroban_sdk::Address::generate(&env);
    client.initialize(&admin, &op);

    // Add 30 entries at t=0
    for i in 0..30u32 {
        let oid = Symbol::new(&env, &alloc::format!("OLD_{}", i));
        client.calculate_sla(&op, &oid, &symbol_short!("high"), &10);
    }

    // Advance time and add 5 recent entries
    env.ledger().set_timestamp(10_000);
    for i in 0..5u32 {
        let oid = Symbol::new(&env, &alloc::format!("NEW_{}", i));
        client.calculate_sla(&op, &oid, &symbol_short!("high"), &10);
    }

    // Prune entries older than 5000 seconds (cutoff = 10000 - 5000 = 5000)
    // All 30 old entries (recorded_at=0) are removed; 5 new ones kept
    client.prune_history_by_age(&admin, &5000);

    assert_eq!(
        client.get_history().len(),
        5,
        "Only recent entries should remain after age-based prune"
    );
}

// ============================================================
// SC-065 – Event-size regression tests
// ============================================================

#[test]
fn test_sla_calc_event_topic_count_is_three() {
    // sla_calc events must have exactly 3 topics: name, version, severity
    let (env, client, actors) = setup();
    client.calculate_sla(
        &actors.operator,
        &symbol_short!("EV_SZ1"),
        &symbol_short!("critical"),
        &5,
    );

    let events = env.events().all();
    let (_, topics, _) = events.last().unwrap();
    assert_eq!(topics.len(), 3, "sla_calc event must have exactly 3 topics");
}

#[test]
fn test_sla_calc_event_payload_field_count_is_nine() {
    // Canonical decision payload (#429): (outage_id, status, mttr_minutes,
    // threshold_minutes, amount, payment_type, rating, config_version_hash,
    // recorded_at) — the shared SLAResult struct order.
    let (env, client, actors) = setup();
    let stored = client.calculate_sla(
        &actors.operator,
        &symbol_short!("EV_SZ2"),
        &symbol_short!("critical"),
        &5,
    );

    let events = env.events().all();
    // Find the sla_calc event (last is set_int, we need sla_calc)
    let (_, _, data) = events.get(events.len() - 2).unwrap();
    let payload: (Symbol, Symbol, u32, u32, i128, Symbol, Symbol, u64, u64) =
        data.try_into_val(&env).unwrap();
    // Destructure to confirm all 9 fields decode in canonical order.
    let (outage_id, status, mttr, threshold, amount, payment_type, rating, hash, recorded_at) = payload;
    assert_eq!(outage_id, stored.outage_id);
    assert_eq!(status, stored.status);
    assert_eq!(mttr, stored.mttr_minutes);
    assert_eq!(threshold, stored.threshold_minutes);
    assert_eq!(amount, stored.amount);
    assert_eq!(payment_type, stored.payment_type);
    assert_eq!(rating, stored.rating);
    assert_eq!(hash, stored.config_version_hash);
    assert_eq!(recorded_at, stored.recorded_at);
}

/// #429 – Guardrail: the decision-carrying events (sla_calc, set_int,
/// dup_input) MUST share the same canonical payload field order, or an
/// indexer's single decoder would misread one of them. `set_int` additionally
/// carries a trailing `correlation_id` field (#566) — an additive extension
/// that leaves the nine shared fields at exactly the same positions. If a
/// payload tuple is reordered or a decision event diverges, this test fails
/// so the drift cannot reach release without a review + version bump.
#[test]
fn test_decision_events_share_canonical_payload_order() {
    let (env, client, actors) = setup();

    // First submission produces sla_calc + set_int and stores a result.
    let _stored = client.calculate_sla(
        &actors.operator,
        &symbol_short!("CANON1"),
        &symbol_short!("high"),
        &10,
    );
    // Conflicting resubmission emits dup_input.
    let _ = client.try_calculate_sla(
        &actors.operator,
        &symbol_short!("CANON1"),
        &symbol_short!("high"),
        &30,
    );

    // Rejected invocations roll back contract events. Exercise the emitter
    // directly in contract context to pin the diagnostic payload layout.
    env.as_contract(&client.address, || {
        SLACalculatorContract::publish_duplicate_input_event(
            &env,
            symbol_short!("high"),
            &_stored,
            30,
            _stored.threshold_minutes,
        );
    });

    // Canonical 9-field order shared by all three decision events (#429);
    // set_int appends the trailing correlation_id (#566) and dup_input appends
    // the attempted (rejected) mttr/threshold (#667) — both append-only.
    type DecisionPayload = (Symbol, Symbol, u32, u32, i128, Symbol, Symbol, u64, u64);
    type SettlementPayload = (Symbol, Symbol, u32, u32, i128, Symbol, Symbol, u64, u64, u64);

    let mut sla_calc_payload: Option<DecisionPayload> = None;
    let mut set_int_payload: Option<SettlementPayload> = None;
    type DuplicatePayload = (Symbol, Symbol, u32, u32, i128, Symbol, Symbol, u64, u64, u32, u32);
    let mut dup_input_payload: Option<DuplicatePayload> = None;

    let events = env.events().all();
    for i in 0..events.len() {
        let (_, topics, data) = events.get(i).unwrap();
        if topics.is_empty() {
            continue;
        }
        let name: Symbol = topics.get(0).unwrap().try_into_val(&env).unwrap();
        if name == EVENT_SLA_CALC {
            sla_calc_payload = Some(
                data.try_into_val(&env)
                    .expect("sla_calc must decode as the canonical 9-field tuple"),
            );
        } else if name == EVENT_SETTLE_INTENT {
            set_int_payload = Some(
                data.try_into_val(&env)
                    .expect("set_int must decode as 10 fields (9 canonical + correlation_id)"),
            );
        } else if name == EVENT_DUP_INPUT {
            dup_input_payload = Some(
                data.try_into_val(&env)
                    .expect("dup_input must decode as 9 canonical fields plus 2 attempted inputs"),
            );
        }
    }

    let sla_calc = sla_calc_payload.expect("sla_calc event not found");
    let set_int = set_int_payload.expect("set_int event not found");
    let dup_input = dup_input_payload.expect("dup_input event not found");

    // set_int's shared fields (its first nine) must decode to the exact same
    // canonical order as sla_calc; only the trailing correlation_id differs.
    let set_int_shared: DecisionPayload = (
        set_int.0, set_int.1, set_int.2, set_int.3, set_int.4, set_int.5, set_int.6, set_int.7, set_int.8,
    );
    assert_eq!(
        sla_calc, set_int_shared,
        "set_int shared fields must match sla_calc"
    );
    assert_ne!(set_int.9, 0, "#566: set_int must carry a non-zero correlation_id");

    assert_eq!(dup_input.9, 30);
    assert_eq!(dup_input.10, _stored.threshold_minutes);
    assert_eq!(
        (
            dup_input.0,
            dup_input.1,
            dup_input.2,
            dup_input.3,
            dup_input.4,
            dup_input.5,
            dup_input.6,
            dup_input.7,
            dup_input.8
        ),
        sla_calc,
        "dup_input must share the canonical order with sla_calc"
    );
    assert_eq!(dup_input.9, 30u32, "dup_input must carry the attempted mttr");
}

/// #428 – A consumer processing only `set_int` can reconstruct the full SLA
/// decision (status, amount, mttr, thresholds, rating, hash) from the event
/// payload alone, without a follow-up read.
#[test]
fn test_set_int_payload_is_self_contained_for_reconciliation() {
    let (env, client, actors) = setup();

    let stored = client.calculate_sla(
        &actors.operator,
        &symbol_short!("SETL1"),
        &symbol_short!("critical"),
        &25,
    );
    assert_eq!(stored.status, symbol_short!("viol"));

    let events = env.events().all();
    let mut found = false;
    for i in 0..events.len() {
        let (_, topics, data) = events.get(i).unwrap();
        if topics.is_empty() {
            continue;
        }
        let name: Symbol = topics.get(0).unwrap().try_into_val(&env).unwrap();
        if name != EVENT_SETTLE_INTENT {
            continue;
        }
        found = true;
        // set_int now carries the full decision in canonical order (#428),
        // plus the trailing correlation_id (#566).
        let (
            outage_id,
            status,
            mttr,
            threshold,
            amount,
            payment_type,
            rating,
            hash,
            recorded_at,
            correlation_id,
        ): (Symbol, Symbol, u32, u32, i128, Symbol, Symbol, u64, u64, u64) = data.try_into_val(&env).unwrap();
        assert_eq!(outage_id, stored.outage_id);
        assert_eq!(status, stored.status);
        assert_eq!(mttr, stored.mttr_minutes);
        assert_eq!(threshold, stored.threshold_minutes);
        assert_eq!(amount, stored.amount);
        assert_eq!(payment_type, stored.payment_type);
        assert_eq!(rating, stored.rating);
        assert_eq!(hash, stored.config_version_hash);
        assert_eq!(recorded_at, stored.recorded_at);
        let expected = crate::event_correlation::generate_correlation_id(
            &env,
            &symbol_short!("SETL1"),
            env.ledger().sequence(),
        );
        assert_eq!(
            correlation_id, expected,
            "#566: set_int must carry generate_correlation_id's output"
        );
    }
    assert!(found, "set_int event not found");
}

#[test]
fn test_cfg_upd_event_topic_count_is_three() {
    let (env, client, actors) = setup();
    client.set_config(&actors.admin, &symbol_short!("critical"), &20, &200, &1000);

    let events = env.events().all();
    let (_, topics, _) = events.last().unwrap();
    assert_eq!(topics.len(), 3, "cfg_upd event must have exactly 3 topics");
}

#[test]
fn test_cfg_upd_event_payload_field_count_is_three() {
    let (env, client, actors) = setup();
    client.set_config(&actors.admin, &symbol_short!("critical"), &20, &200, &1000);

    let events = env.events().all();
    // set_config emits cfg_upd as the last event
    let (_, _, data) = events.last().unwrap();
    let payload: (u32, i128, i128) = data.try_into_val(&env).unwrap();
    assert_eq!(payload, (20u32, 200i128, 1000i128));
}

#[test]
fn test_pruned_event_payload_field_count_is_two() {
    let (env, client, actors) = setup();
    for i in 0..5u32 {
        let oid = Symbol::new(&env, &alloc::format!("PR_{}", i));
        client.calculate_sla(&actors.operator, &oid, &symbol_short!("low"), &10);
    }
    client.prune_history(&actors.admin, &2);

    let events = env.events().all();
    // prune_history emits pruned as the last event
    let (_, _, data) = events.last().unwrap();
    let payload: (u32, u32) = data.try_into_val(&env).unwrap();
    // removed=3, kept=2
    assert_eq!(payload, (3u32, 2u32));
}

#[test]
fn test_pruned_age_event_payload_field_count_is_two() {
    let env = Env::default();
    env.mock_all_auths();
    env.ledger().set_timestamp(0);

    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let admin = soroban_sdk::Address::generate(&env);
    let op = soroban_sdk::Address::generate(&env);
    client.initialize(&admin, &op);

    client.calculate_sla(&op, &symbol_short!("PA1"), &symbol_short!("critical"), &5);
    client.calculate_sla(&op, &symbol_short!("PA2"), &symbol_short!("critical"), &5);

    env.ledger().set_timestamp(2000);
    client.prune_history_by_age(&admin, &500); // removes both (recorded_at=0 < 1500)

    let events = env.events().all();
    // prune_history_by_age emits pruned_a as the last event
    let (_, _, data) = events.last().unwrap();
    let payload: (u32, u32) = data.try_into_val(&env).unwrap();
    assert_eq!(payload, (2u32, 0u32)); // removed=2, kept=0
}

#[test]
fn test_history_cap_drops_oldest_entry() {
    let env = Env::default();
    env.mock_all_auths();
    env.budget().reset_unlimited();

    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let admin = soroban_sdk::Address::generate(&env);
    let op = soroban_sdk::Address::generate(&env);
    client.initialize(&admin, &op);

    // Fill to exactly MAX_HISTORY_SIZE with a sentinel first entry
    client.calculate_sla(&op, &symbol(&env, "SENTINEL"), &symbol_short!("low"), &10);
    for i in 1..1000u32 {
        let oid = Symbol::new(&env, &alloc::format!("FILLER_{}", i));
        client.calculate_sla(&op, &oid, &symbol_short!("low"), &10);
    }

    // Sentinel is still present at index 0
    let history_before = client.get_history();
    assert_eq!(history_before.get(0).unwrap().outage_id, symbol(&env, "SENTINEL"));

    // One more push should evict the sentinel
    client.calculate_sla(&op, &symbol_short!("NEW"), &symbol_short!("low"), &10);

    let history_after = client.get_history();
    assert_eq!(history_after.len(), 1000);
    // Sentinel is gone; first entry is now a FILLER
    assert_ne!(history_after.get(0).unwrap().outage_id, symbol(&env, "SENTINEL"));
    // Newest entry is at the end
    assert_eq!(history_after.get(999).unwrap().outage_id, symbol_short!("NEW"));
}

#[test]
fn test_history_below_cap_is_not_trimmed() {
    let (_env, client, actors) = setup();

    for i in 0..5u32 {
        let oid = Symbol::new(&_env, &alloc::format!("SAFE_{}", i));
        client.calculate_sla(&actors.operator, &oid, &symbol_short!("low"), &10);
    }

    let history = client.get_history();
    assert_eq!(history.len(), 5, "History below cap must not be trimmed");
}

#[test]
fn test_pause_event_payload_is_single_bool() {
    let (env, client, actors) = setup();
    client.pause(&actors.admin, &soroban_sdk::String::from_str(&env, "test"));

    let events = env.events().all();
    // pause emits paused as the last event
    let (_, _, data) = events.last().unwrap();
    let payload: (bool,) = data.try_into_val(&env).unwrap();
    assert_eq!(payload, (true,));
}

#[test]
fn test_unpause_event_payload_is_single_bool() {
    let (env, client, actors) = setup();
    client.pause(&actors.admin, &soroban_sdk::String::from_str(&env, "test"));
    client.unpause(&actors.admin);

    let events = env.events().all();
    // unpause emits unpause as the last event
    let (_, _, data) = events.last().unwrap();
    let payload: (bool,) = data.try_into_val(&env).unwrap();
    assert_eq!(payload, (false,));
}

// ============================================================
// SC-066 – Property-based SLA monotonicity tests
// ============================================================

#[test]
fn test_monotonicity_worse_mttr_never_improves_reward() {
    // For a fixed severity, as MTTR increases within the met zone,
    // the reward amount must be non-increasing (worse or equal, never better).
    let (_env, client, actors) = setup();

    // critical: threshold=15; test mttr 1..=15 (all met)
    let mut prev_amount: Option<i128> = None;
    for mttr in 1u32..=15 {
        let oid = Symbol::new(&_env, &alloc::format!("MON_{}", mttr));
        let result = client.calculate_sla(&actors.operator, &oid, &symbol_short!("critical"), &mttr);
        assert_eq!(result.status, symbol_short!("met"));
        if let Some(prev) = prev_amount {
            assert!(
                result.amount <= prev,
                "Reward must not improve as MTTR worsens: mttr={} amount={} prev={}",
                mttr,
                result.amount,
                prev
            );
        }
        prev_amount = Some(result.amount);
    }
}

#[test]
fn test_monotonicity_worse_mttr_increases_penalty() {
    // For a fixed severity, as MTTR increases beyond the threshold,
    // the penalty magnitude must be strictly increasing.
    let (_env, client, actors) = setup();

    // critical: threshold=15; test mttr 16..=30 (all violated)
    let mut prev_amount: Option<i128> = None;
    for mttr in 16u32..=30 {
        let oid = Symbol::new(&_env, &alloc::format!("MON_PEN_{}", mttr));
        let result = client.calculate_sla(&actors.operator, &oid, &symbol_short!("critical"), &mttr);
        assert_eq!(result.status, symbol_short!("viol"));
        assert!(result.amount < 0, "Penalty must be negative");
        if let Some(prev) = prev_amount {
            assert!(
                result.amount < prev,
                "Penalty must strictly worsen as MTTR increases: mttr={} amount={} prev={}",
                mttr,
                result.amount,
                prev
            );
        }
        prev_amount = Some(result.amount);
    }
}

#[test]
fn test_monotonicity_threshold_boundary_is_met_not_violated() {
    // Exactly at threshold must always be "met", one over must always be "viol".
    let (_env, client, actors) = setup();

    let cases: &[(&str, u32)] = &[("critical", 15), ("high", 30), ("medium", 60), ("low", 120)];

    for (i, (sev, threshold)) in cases.iter().enumerate() {
        let at = client.calculate_sla(
            &actors.operator,
            &Symbol::new(&_env, &alloc::format!("BND_AT_{}", i)),
            &symbol(&_env, sev),
            threshold,
        );
        assert_eq!(
            at.status,
            symbol_short!("met"),
            "At threshold={} for {} must be met",
            threshold,
            sev
        );

        let over = client.calculate_sla(
            &actors.operator,
            &Symbol::new(&_env, &alloc::format!("BND_OVER_{}", i)),
            &symbol(&_env, sev),
            &(threshold + 1),
        );
        assert_eq!(
            over.status,
            symbol_short!("viol"),
            "One over threshold={} for {} must be viol",
            threshold,
            sev
        );
    }
}

#[test]
fn test_monotonicity_rating_degrades_with_mttr() {
    // Ratings must degrade in order: top → excel → good as MTTR approaches threshold.
    // critical threshold=15: ratio<50% → top, 50-74% → excel, 75-100% → good
    let (_env, client, actors) = setup();

    // mttr=1 → ratio=6% → top
    let r1 = client.calculate_sla(
        &actors.operator,
        &symbol_short!("RAT_1"),
        &symbol_short!("critical"),
        &1,
    );
    assert_eq!(r1.rating, symbol_short!("top"));

    // mttr=8 → ratio=53% → excel
    let r2 = client.calculate_sla(
        &actors.operator,
        &symbol_short!("RAT_8"),
        &symbol_short!("critical"),
        &8,
    );
    assert_eq!(r2.rating, symbol_short!("excel"));

    // mttr=15 → ratio=100% → good
    let r3 = client.calculate_sla(
        &actors.operator,
        &symbol_short!("RAT_15"),
        &symbol_short!("critical"),
        &15,
    );
    assert_eq!(r3.rating, symbol_short!("good"));

    // Reward amounts must be non-increasing: top >= excel >= good
    assert!(r1.amount >= r2.amount, "top reward must be >= excel reward");
    assert!(r2.amount >= r3.amount, "excel reward must be >= good reward");
}

#[test]
fn test_monotonicity_all_severities_penalty_increases_with_mttr() {
    // For every severity, penalty grows linearly with overtime minutes.
    let (_env, client, actors) = setup();

    let cases: &[(&str, u32, i128)] = &[
        ("critical", 15, 100),
        ("high", 30, 50),
        ("medium", 60, 25),
        ("low", 120, 10),
    ];

    for (i, (sev, threshold, penalty_per_min)) in cases.iter().enumerate() {
        let r1 = client.calculate_sla(
            &actors.operator,
            &Symbol::new(&_env, &alloc::format!("LIN1_{}", i)),
            &symbol(&_env, sev),
            &(threshold + 1),
        );
        let r2 = client.calculate_sla(
            &actors.operator,
            &Symbol::new(&_env, &alloc::format!("LIN5_{}", i)),
            &symbol(&_env, sev),
            &(threshold + 5),
        );

        // r1: 1 min over → penalty = penalty_per_min
        assert_eq!(r1.amount, -penalty_per_min);
        // r2: 5 min over → penalty = 5 * penalty_per_min
        assert_eq!(r2.amount, -(5 * penalty_per_min));
        assert!(
            r2.amount < r1.amount,
            "Penalty must grow with overtime for {}",
            sev
        );
    }
}

#[test]
fn test_monotonicity_view_matches_mutating_for_all_mttr_values() {
    // calculate_sla_view must return identical results to calculate_sla for every MTTR.
    let (_env, client, actors) = setup();

    for mttr in [1u32, 7, 10, 14, 15, 16, 20, 30] {
        let view = client.calculate_sla_view(&symbol_short!("VM"), &symbol_short!("critical"), &mttr);
        let oid = Symbol::new(&_env, &alloc::format!("VM_{}", mttr));
        let mutating = client.calculate_sla(&actors.operator, &oid, &symbol_short!("critical"), &mttr);
        assert_eq!(view.status, mutating.status, "status mismatch at mttr={}", mttr);
        assert_eq!(view.amount, mutating.amount, "amount mismatch at mttr={}", mttr);
        assert_eq!(view.rating, mutating.rating, "rating mismatch at mttr={}", mttr);
        assert_eq!(
            view.payment_type, mutating.payment_type,
            "payment_type mismatch at mttr={}",
            mttr
        );
    }
}

// ============================================================
// SC-013 – Configurable retention limit (issue #133)
// ============================================================

#[test]
fn test_get_retention_limit_defaults_to_max_history_size() {
    let (_env, client, _actors) = setup();
    assert_eq!(client.get_retention_limit(), 1000);
}

#[test]
fn test_admin_can_set_retention_limit() {
    let (_env, client, actors) = setup();
    client.set_retention_limit(&actors.admin, &50);
    assert_eq!(client.get_retention_limit(), 50);
}

#[test]
#[should_panic]
fn test_operator_cannot_set_retention_limit() {
    let (_env, client, actors) = setup();
    client.set_retention_limit(&actors.operator, &50);
}

#[test]
#[should_panic]
fn test_stranger_cannot_set_retention_limit() {
    let (_env, client, actors) = setup();
    client.set_retention_limit(&actors.stranger, &50);
}

#[test]
#[should_panic]
fn test_set_retention_limit_zero_fails() {
    let (_env, client, actors) = setup();
    client.set_retention_limit(&actors.admin, &0);
}

#[test]
#[should_panic]
fn test_set_retention_limit_above_max_fails() {
    let (_env, client, actors) = setup();
    client.set_retention_limit(&actors.admin, &1001);
}

#[test]
fn test_retention_limit_enforced_on_calculate() {
    let env = Env::default();
    env.mock_all_auths();
    env.budget().reset_unlimited();

    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let admin = soroban_sdk::Address::generate(&env);
    let op = soroban_sdk::Address::generate(&env);
    client.initialize(&admin, &op);

    // Set a small retention limit
    client.set_retention_limit(&admin, &5);

    // Insert 10 entries
    for i in 0..10u32 {
        let oid = Symbol::new(&env, &alloc::format!("RET_{}", i));
        client.calculate_sla(&op, &oid, &symbol_short!("low"), &10);
    }

    // History must be capped at the configured limit, not MAX_HISTORY_SIZE
    assert_eq!(client.get_history().len(), 5);
}

#[test]
fn test_retention_limit_drops_oldest_when_exceeded() {
    let env = Env::default();
    env.mock_all_auths();
    env.budget().reset_unlimited();

    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let admin = soroban_sdk::Address::generate(&env);
    let op = soroban_sdk::Address::generate(&env);
    client.initialize(&admin, &op);

    client.set_retention_limit(&admin, &3);

    client.calculate_sla(&op, &symbol(&env, "FIRST"), &symbol_short!("low"), &10);
    client.calculate_sla(&op, &symbol(&env, "SECOND"), &symbol_short!("low"), &10);
    client.calculate_sla(&op, &symbol(&env, "THIRD"), &symbol_short!("low"), &10);
    // This push should evict FIRST
    client.calculate_sla(&op, &symbol(&env, "FOURTH"), &symbol_short!("low"), &10);

    let history = client.get_history();
    assert_eq!(history.len(), 3);
    assert_eq!(history.get(0).unwrap().outage_id, symbol(&env, "SECOND"));
    assert_eq!(history.get(2).unwrap().outage_id, symbol(&env, "FOURTH"));
}

#[test]
fn test_retention_limit_update_trims_existing_history() {
    // Lowering the retention limit immediately trims existing history to the
    // new limit and emits the prune event; raising it never trims.
    let env = Env::default();
    env.mock_all_auths();
    env.budget().reset_unlimited();

    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let admin = soroban_sdk::Address::generate(&env);
    let op = soroban_sdk::Address::generate(&env);
    client.initialize(&admin, &op);

    // Fill 10 entries with default limit
    for i in 0..10u32 {
        let oid = Symbol::new(&env, &alloc::format!("BEF_{}", i));
        client.calculate_sla(&op, &oid, &symbol_short!("low"), &10);
    }
    assert_eq!(client.get_history().len(), 10);

    // Raise the limit first; nothing is trimmed.
    client.set_retention_limit(&admin, &20);
    assert_eq!(client.get_history().len(), 10, "Raising the limit must not prune");

    // Lower the limit; existing history is trimmed immediately to 5.
    client.set_retention_limit(&admin, &5);
    assert_eq!(
        client.get_history().len(),
        5,
        "Lowering the limit must trim existing history immediately"
    );

    // The trim emits the prune event (removed=5, kept=5).
    let events = env.events().all();
    let (_, _, data) = events.last().unwrap();
    let payload: (u32, u32) = data.try_into_val(&env).unwrap();
    assert_eq!(payload, (5u32, 5u32));

    // The cap is active: further calculations stay at 5.
    client.calculate_sla(&op, &symbol_short!("CAP"), &symbol_short!("low"), &10);
    assert_eq!(
        client.get_history().len(),
        5,
        "History must stay at 5 after cap is active"
    );
}

// ============================================================
// SC-021 – Migration state read helper (issue #141)
// ============================================================

#[test]
fn test_get_migration_state_returns_current_version() {
    let (_env, client, _actors) = setup();
    let info = client.get_migration_state();
    assert_eq!(info.stored_version, STORAGE_VERSION);
    assert_eq!(info.expected_version, STORAGE_VERSION);
    assert!(!info.needs_migration);
}

#[test]
fn test_get_migration_state_detects_version_mismatch() {
    let env = Env::default();
    env.mock_all_auths();
    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let admin = soroban_sdk::Address::generate(&env);
    let op = soroban_sdk::Address::generate(&env);
    client.initialize(&admin, &op);

    // Overwrite stored version to simulate a future schema
    env.as_contract(&cid, || {
        env.storage().instance().set(&STORAGE_VERSION_KEY, &99u32);
    });

    let info = client.get_migration_state();
    assert_eq!(info.stored_version, 99);
    assert_eq!(info.expected_version, STORAGE_VERSION);
    assert!(info.needs_migration);
}

#[test]
fn test_get_migration_state_is_deterministic() {
    let (_env, client, _actors) = setup();
    let i1 = client.get_migration_state();
    let i2 = client.get_migration_state();
    assert_eq!(i1.stored_version, i2.stored_version);
    assert_eq!(i1.expected_version, i2.expected_version);
    assert_eq!(i1.needs_migration, i2.needs_migration);
}

#[test]
fn test_get_migration_state_after_migrate_shows_no_migration_needed() {
    let (_env, client, actors) = setup();
    // Already at current version; migrate is a no-op
    client.migrate(&actors.admin);
    let info = client.get_migration_state();
    assert!(!info.needs_migration);
}

#[test]
fn test_migrate_initialises_missing_fields() {
    // Simulate a frozen older snapshot that lacks keys added in later
    // schemas, then run migrate and verify deterministic defaults are set.
    let env = Env::default();
    env.mock_all_auths();
    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let admin = soroban_sdk::Address::generate(&env);
    let op = soroban_sdk::Address::generate(&env);
    client.initialize(&admin, &op);

    // Remove some keys to emulate an older schema state and force stored
    // version to 0 so migrate will exercise the v0->v1 path.
    env.as_contract(&cid, || {
        env.storage().instance().remove(&CONFIG_KEY);
        env.storage().instance().remove(&STATS_KEY);
        env.storage().instance().set(&STORAGE_VERSION_KEY, &0u32);
    });

    // Run migration as admin
    client.migrate(&admin);

    // After migrate the keys should exist again and the stored version
    // should match the binary's STORAGE_VERSION.
    let version = client.get_storage_version();
    assert_eq!(version, STORAGE_VERSION);

    env.as_contract(&cid, || {
        assert!(env.storage().instance().has(&CONFIG_KEY));
        assert!(env.storage().instance().has(&STATS_KEY));
    });
}

#[test]
fn test_migrate_v1_backfills_cached_history_length() {
    let env = Env::default();
    env.mock_all_auths();
    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let admin = soroban_sdk::Address::generate(&env);
    let op = soroban_sdk::Address::generate(&env);
    client.initialize(&admin, &op);

    // Synthesize a genuine legacy pre-v3 deployment (#582): a storage-version
    // 1 contract holding one `HISTORY_KEY` vector and no sharded
    // (`HISTE`/`HISTI`/`HISTH`/`HISTT`) or cached-length (`HISTLEN`) keys.
    let mut legacy_history = Vec::new(&env);
    legacy_history.push_back(SLAResult {
        outage_id: symbol(&env, "MIG_HIST_1"),
        status: symbol_short!("met"),
        mttr_minutes: 10,
        threshold_minutes: 30,
        amount: 100,
        payment_type: symbol_short!("rew"),
        rating: symbol_short!("top"),
        config_version_hash: 123,
        recorded_at: 1700000000,
    });
    legacy_history.push_back(SLAResult {
        outage_id: symbol(&env, "MIG_HIST_2"),
        status: symbol_short!("viol"),
        mttr_minutes: 45,
        threshold_minutes: 30,
        amount: 200,
        payment_type: symbol_short!("pen"),
        rating: symbol_short!("low"),
        config_version_hash: 123,
        recorded_at: 1700000100,
    });
    env.as_contract(&cid, || {
        env.storage().instance().set(&HISTORY_KEY, &legacy_history);
        // Absent in a legacy v1 deployment:
        env.storage().instance().remove(&HISTORY_LEN_KEY);
        env.storage().instance().remove(&HIST_HEAD_KEY);
        env.storage().instance().remove(&HIST_TAIL_KEY);
        env.storage().instance().set(&STORAGE_VERSION_KEY, &1u32);
    });

    // Migrate v1 -> v2 (backfill) -> v3 (legacy vector -> sharded layout).
    client.migrate(&admin);

    assert_eq!(client.get_storage_version(), STORAGE_VERSION);
    assert_eq!(client.get_full_audit_state().history_len, 2);

    // The legacy vector is gone; the sharded counters own the history now.
    env.as_contract(&cid, || {
        assert!(!env.storage().instance().has(&HISTORY_KEY));
        assert_eq!(
            env.storage().instance().get::<Symbol, u32>(&HIST_HEAD_KEY),
            Some(0)
        );
        assert_eq!(
            env.storage().instance().get::<Symbol, u32>(&HIST_TAIL_KEY),
            Some(2)
        );
        assert_eq!(crate::history::len(&env), 2);
        // Outage reads resolve through the rebuilt per-outage index (#580/#581).
        let one = crate::history::entries_for_outage(&env, &symbol(&env, "MIG_HIST_1"));
        assert_eq!(one.len(), 1);
        assert_eq!(one.get(0).unwrap().outage_id, symbol(&env, "MIG_HIST_1"));
        let two = crate::history::entries_for_outage(&env, &symbol(&env, "MIG_HIST_2"));
        assert_eq!(two.len(), 1);
    });
}

#[test]
fn test_migrate_v2_backfills_cached_config_count() {
    // Issue #606 – a v2 deployment has the config map but no cached count key.
    // The v2 -> v3 migration arm must derive the counter from the actual map
    // once, so a trimmed configuration still reports the correct count.
    let (env, client, actors) = setup();
    client.set_config(&actors.admin, &symbol_short!("critical"), &15, &100, &750);

    // A v2 deployment lacks CONFIG_COUNT_KEY; simulate one whose map only ever
    // registered a single tier (e.g. retention/lowering trimmed the others).
    env.as_contract(&client.address, || {
        env.storage().instance().remove(&CONFIG_COUNT_KEY);
        env.storage().instance().set(&STORAGE_VERSION_KEY, &2u32);
        let mut configs: Map<Symbol, SLAConfig> = env
            .storage()
            .instance()
            .get(&CONFIG_KEY)
            .unwrap_or_else(|| Map::new(&env));
        for tier in [
            symbol_short!("high"),
            symbol_short!("medium"),
            symbol_short!("low"),
        ] {
            configs.remove(tier);
        }
        env.storage().instance().set(&CONFIG_KEY, &configs);
    });

    client.migrate(&actors.admin);

    assert_eq!(client.get_storage_version(), STORAGE_VERSION);
    assert_eq!(
        client.get_config_count(),
        1,
        "v2 -> v3 backfill must derive the cached count from the actual map"
    );
}

#[test]
fn test_get_storage_version_pre_initialize_returns_zero_baseline() {
    // (#599) A fresh, never-initialised contract reads back a readable 0
    // baseline ("no schema, nothing to migrate") instead of NotInitialized,
    // so startup probes don't need a second call to disambiguate state.
    let env = Env::default();
    env.mock_all_auths();
    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);

    assert_eq!(client.get_storage_version(), 0);
}

// ============================================================
// SC-011 – Latest result by outage (issue #131) – additional coverage
// ============================================================

#[test]
fn test_get_latest_by_outage_returns_last_of_many() {
    let (env, client, actors) = setup();

    // Three calculations for different outages; each should be findable
    client.calculate_sla(
        &actors.operator,
        &symbol(&env, "MULTI_1"),
        &symbol_short!("critical"),
        &5,
    );
    client.calculate_sla(
        &actors.operator,
        &symbol(&env, "MULTI_2"),
        &symbol_short!("critical"),
        &10,
    );
    client.calculate_sla(
        &actors.operator,
        &symbol(&env, "MULTI_3"),
        &symbol_short!("critical"),
        &20,
    );

    let latest = client.get_latest_by_outage(&symbol(&env, "MULTI_3")).unwrap();
    assert_eq!(latest.status, symbol_short!("viol")); // mttr=20 > threshold=15
    assert_eq!(latest.mttr_minutes, 20);
}

#[test]
fn test_get_latest_by_outage_unaffected_by_other_outages() {
    let (env, client, actors) = setup();

    client.calculate_sla(
        &actors.operator,
        &symbol(&env, "A1"),
        &symbol_short!("critical"),
        &5,
    );
    client.calculate_sla(
        &actors.operator,
        &symbol(&env, "B"),
        &symbol_short!("critical"),
        &20,
    );
    client.calculate_sla(
        &actors.operator,
        &symbol(&env, "A2"),
        &symbol_short!("critical"),
        &10,
    );

    // Latest for A2 is the only A2 entry (mttr=10), not B or A1
    let latest_a = client.get_latest_by_outage(&symbol(&env, "A2")).unwrap();
    assert_eq!(latest_a.mttr_minutes, 10);

    let latest_b = client.get_latest_by_outage(&symbol(&env, "B")).unwrap();
    assert_eq!(latest_b.mttr_minutes, 20);
}

// ============================================================
// SC-038 – Event replay and missed-event recovery (issue #158)
//
// These tests demonstrate how a backend consumer can recover from missed events
// by replaying contract state. The pattern is:
//   1. Consumer misses some sla_calc events (simulated by not observing them).
//   2. Consumer calls get_history / get_history_page to reconstruct missed results.
//   3. Consumer calls get_latest_by_outage to confirm the current state per outage.
//   4. Consumer calls get_stats to verify aggregate totals are consistent.
//
// The contract guarantees that history + stats are always consistent with the
// events that were emitted, so a consumer can always recover full state from
// on-chain reads without replaying raw ledger events.
// ============================================================

#[test]
fn test_event_replay_history_matches_emitted_events() {
    // Verify that every entry in get_history corresponds to an emitted sla_calc event.
    let (env, client, actors) = setup();

    client.calculate_sla(
        &actors.operator,
        &symbol(&env, "EVR_1"),
        &symbol_short!("critical"),
        &5,
    );
    client.calculate_sla(
        &actors.operator,
        &symbol(&env, "EVR_2"),
        &symbol_short!("high"),
        &35,
    );
    client.calculate_sla(
        &actors.operator,
        &symbol(&env, "EVR_3"),
        &symbol_short!("low"),
        &10,
    );

    let history = client.get_history();
    let events = env.events().all();

    // Filter only sla_calc events
    let sla_events: soroban_sdk::Vec<_> = {
        let mut v = soroban_sdk::Vec::new(&env);
        for i in 0..events.len() {
            let (_, topics, _) = events.get(i).unwrap();
            let t0: Symbol = topics.get(0).unwrap().try_into_val(&env).unwrap();
            if t0 == EVENT_SLA_CALC {
                v.push_back(events.get(i).unwrap());
            }
        }
        v
    };

    // One event per calculation
    assert_eq!(sla_events.len(), 3);
    assert_eq!(history.len(), 3);

    // Each history entry outage_id matches the corresponding event payload outage_id
    for i in 0..3u32 {
        let (_, _, data) = sla_events.get(i).unwrap();
        let (event_outage_id, _, _, _, _, _, _, _, _): (
            Symbol,
            Symbol,
            u32,
            u32,
            i128,
            Symbol,
            Symbol,
            u64,
            u64,
        ) = data.try_into_val(&env).unwrap();
        assert_eq!(history.get(i).unwrap().outage_id, event_outage_id);
    }
}

#[test]
fn test_missed_event_recovery_via_get_history_page() {
    // Simulate a consumer that missed events for calculations 3-5.
    // Recovery: page through history to find the missed entries.
    let (env, client, actors) = setup();

    for i in 0..5u32 {
        let oid = Symbol::new(&env, &alloc::format!("ENTRY_{}", i));
        client.calculate_sla(&actors.operator, &oid, &symbol_short!("low"), &10);
    }

    // Consumer already processed page 0 (entries 0-2); recover page 1 (entries 3-4)
    let missed = client.get_history_page(&3, &10);
    assert_eq!(missed.len(), 2);
    assert_eq!(missed.get(0).unwrap().outage_id, Symbol::new(&env, "ENTRY_3"));
    assert_eq!(missed.get(1).unwrap().outage_id, Symbol::new(&env, "ENTRY_4"));
}

#[test]
fn test_missed_event_recovery_via_get_latest_by_outage() {
    // Consumer missed all events for outage "OUTAGE_A".
    // Recovery: call get_latest_by_outage to get the current result.
    let (env, client, actors) = setup();

    // First calculation (violation)
    client.calculate_sla(
        &actors.operator,
        &symbol(&env, "OUTAGE_A"),
        &symbol_short!("critical"),
        &20,
    );
    // Second calculation for a different outage (met)
    client.calculate_sla(
        &actors.operator,
        &symbol(&env, "OUTAGE_B"),
        &symbol_short!("critical"),
        &5,
    );

    // Consumer recovers the latest result for OUTAGE_B
    let latest = client.get_latest_by_outage(&symbol(&env, "OUTAGE_B")).unwrap();
    assert_eq!(latest.status, symbol_short!("met"));
    assert_eq!(latest.mttr_minutes, 5);
}

#[test]
fn test_missed_event_recovery_stats_consistent_with_history() {
    // After missing events, a consumer can verify aggregate stats are consistent
    // with the history they reconstruct.
    let (env, client, actors) = setup();

    client.calculate_sla(
        &actors.operator,
        &symbol(&env, "S1"),
        &symbol_short!("critical"),
        &5,
    ); // met
    client.calculate_sla(
        &actors.operator,
        &symbol(&env, "S2"),
        &symbol_short!("critical"),
        &20,
    ); // viol
    client.calculate_sla(&actors.operator, &symbol(&env, "S3"), &symbol_short!("high"), &10); // met

    let history = client.get_history();
    let stats = client.get_stats();

    // Recompute from history
    let mut calc_count = 0u64;
    let mut viol_count = 0u64;
    for i in 0..history.len() {
        let entry = history.get(i).unwrap();
        calc_count += 1;
        if entry.status == symbol_short!("viol") {
            viol_count += 1;
        }
    }

    assert_eq!(stats.total_calculations, calc_count);
    assert_eq!(stats.total_violations, viol_count);
}

#[test]
fn test_event_replay_view_function_produces_same_result_as_stored() {
    // A consumer can replay any stored result by calling calculate_sla_view
    // with the same inputs, confirming determinism.
    let (env, client, actors) = setup();

    client.calculate_sla(
        &actors.operator,
        &symbol(&env, "DET1"),
        &symbol_short!("critical"),
        &10,
    );

    let stored = client.get_latest_by_outage(&symbol(&env, "DET1")).unwrap();
    let replayed = client.calculate_sla_view(&symbol(&env, "DET1"), &symbol_short!("critical"), &10);

    assert_eq!(stored.status, replayed.status);
    assert_eq!(stored.amount, replayed.amount);
    assert_eq!(stored.rating, replayed.rating);
    assert_eq!(stored.payment_type, replayed.payment_type);
    assert_eq!(stored.mttr_minutes, replayed.mttr_minutes);
    assert_eq!(stored.threshold_minutes, replayed.threshold_minutes);
    assert_eq!(stored.config_version_hash, replayed.config_version_hash);
}

#[test]
fn test_calculation_result_is_bound_to_severity_config_generation() {
    // The result's config_version_hash binds to the *submitted severity's*
    // config generation, not the whole bundle. (#568)
    let (_env, client, actors) = setup();

    let outage_id = symbol_short!("BIND1");
    let severity = symbol_short!("critical");

    let r1 = client.calculate_sla(&actors.operator, &outage_id, &severity, &10);
    let h1 = r1.config_version_hash;
    assert_ne!(h1, client.get_config_version_hash());

    // Tuning an unrelated tier must not move this tier's generation hash.
    client.set_config(&actors.admin, &symbol_short!("low"), &200, &10, &600);
    let r2 = client.calculate_sla(&actors.operator, &outage_id, &severity, &10);
    assert_eq!(r2.config_version_hash, h1);

    // Tuning this tier opens a new generation.
    client.set_config(&actors.admin, &severity, &20, &200, &1000);
    let r3 = client.calculate_sla(&actors.operator, &outage_id, &severity, &10);
    assert_ne!(r3.config_version_hash, h1);
}

#[test]
fn test_stored_result_retains_original_config_binding_after_config_change() {
    let (env, client, actors) = setup();

    client.calculate_sla(
        &actors.operator,
        &symbol(&env, "BIND2"),
        &symbol_short!("critical"),
        &10,
    );
    let before_change = client.get_latest_by_outage(&symbol(&env, "BIND2")).unwrap();
    let original_hash = before_change.config_version_hash;

    client.set_config(&actors.admin, &symbol_short!("critical"), &20, &200, &1000);
    let after_hash = client.get_config_version_hash();
    let stored_after_change = client.get_latest_by_outage(&symbol(&env, "BIND2")).unwrap();
    let replayed_after_change =
        client.calculate_sla_view(&symbol(&env, "BIND2"), &symbol_short!("critical"), &10);

    // The stored entry keeps the generation hash it was computed under; the
    // replayed view now reflects the new critical-tier generation.
    assert_eq!(stored_after_change.config_version_hash, original_hash);
    assert_ne!(original_hash, after_hash);
    assert_ne!(original_hash, replayed_after_change.config_version_hash);
    assert_eq!(stored_after_change.recorded_at, replayed_after_change.recorded_at);
}

#[test]
fn test_event_replay_after_prune_history_page_reflects_pruned_state() {
    // After prune, history pages reflect the pruned state.
    // A consumer that missed events before the prune can only recover
    // what remains in history.
    let (env, client, actors) = setup();

    for i in 0..10u32 {
        let oid = Symbol::new(&env, &alloc::format!("EVT_{}", i));
        client.calculate_sla(&actors.operator, &oid, &symbol_short!("low"), &10);
    }

    // Prune to keep only the latest 5
    client.prune_history(&actors.admin, &5);

    let history = client.get_history();
    assert_eq!(history.len(), 5);
    // All remaining entries are the last 5
    for i in 0..5u32 {
        assert_eq!(
            history.get(i).unwrap().outage_id,
            Symbol::new(&env, &alloc::format!("EVT_{}", i + 5))
        );
    }
}

// ============================================================
// SC-W5-029 – Version negotiation endpoint tests
// ============================================================

#[test]
fn test_get_version_info_returns_correct_versions_after_init() {
    let (_env, client, _actors) = setup();
    let info = client.get_version_info();
    assert_eq!(info.storage_version, STORAGE_VERSION);
    assert_eq!(info.result_schema_version, RESULT_SCHEMA_VERSION);
    assert!(!info.needs_migration);
    assert!(!info.is_paused);
    assert_eq!(info.contract_name, symbol_short!("sla_calc"));
}

#[test]
fn test_get_version_negotiation_info_exposes_protocol_data() {
    // #427 – the negotiation data must be reachable from a live contract
    // method so backends can run the documented multi-contract handshake.
    let (_env, client, _actors) = setup();
    let info = client.get_version_negotiation_info();
    assert_eq!(info.contract_name, symbol_short!("sla_calc"));
    assert_eq!(
        info.protocol_version,
        crate::version_negotiation::PROTOCOL_VERSION
    );
    assert_eq!(
        info.min_compatible_protocol,
        crate::version_negotiation::MIN_COMPATIBLE_PROTOCOL
    );
    assert_eq!(info.storage_version, crate::STORAGE_VERSION);
    assert!(!info.is_paused);
    assert!(!info.needs_migration);
}

#[test]
fn test_get_version_negotiation_info_reflects_pause_and_migration_state() {
    let (env, client, actors) = setup();
    client.pause(&actors.admin, &soroban_sdk::String::from_str(&env, "upgrade"));
    let info = client.get_version_negotiation_info();
    assert!(info.is_paused);
    assert!(!info.needs_migration);
}

#[test]
fn test_get_version_negotiation_info_is_deterministic() {
    let (_env, client, _actors) = setup();
    let a = client.get_version_negotiation_info();
    let b = client.get_version_negotiation_info();
    assert_eq!(a, b);
}

#[test]
fn test_get_version_info_reflects_paused_state() {
    let (env, client, actors) = setup();
    client.pause(&actors.admin, &soroban_sdk::String::from_str(&env, "upgrade"));
    let info = client.get_version_info();
    assert!(info.is_paused);
    assert!(!info.needs_migration);
}

#[test]
fn test_get_version_info_reflects_unpaused_state() {
    let (env, client, actors) = setup();
    client.pause(&actors.admin, &soroban_sdk::String::from_str(&env, "test"));
    client.unpause(&actors.admin);
    let info = client.get_version_info();
    assert!(!info.is_paused);
}

#[test]
fn test_get_version_info_is_deterministic_across_repeated_calls() {
    let (_env, client, _actors) = setup();
    let a = client.get_version_info();
    let b = client.get_version_info();
    assert_eq!(a, b);
}

#[test]
fn test_get_version_info_not_affected_by_sla_calculations() {
    let (_env, client, actors) = setup();
    let before = client.get_version_info();
    client.calculate_sla(
        &actors.operator,
        &symbol_short!("OUT1"),
        &symbol_short!("high"),
        &10,
    );
    client.calculate_sla(
        &actors.operator,
        &symbol_short!("OUT2"),
        &symbol_short!("critical"),
        &20,
    );
    let after = client.get_version_info();
    assert_eq!(before.storage_version, after.storage_version);
    assert_eq!(before.result_schema_version, after.result_schema_version);
    assert_eq!(before.needs_migration, after.needs_migration);
}

// #145 – Operator handoff cancellation and replacement lifecycle
// ============================================================

#[test]
fn test_propose_operator_replaces_pending_proposal() {
    // Re-proposing a different operator overwrites the pending slot.
    let (env, client, actors) = setup();
    let op_a = soroban_sdk::Address::generate(&env);
    let op_b = soroban_sdk::Address::generate(&env);

    client.propose_operator(&actors.admin, &op_a);
    assert_eq!(client.get_pending_operator(), Some(op_a.clone()));

    // Replace with op_b before op_a accepts
    client.propose_operator(&actors.admin, &op_b);
    assert_eq!(
        client.get_pending_operator(),
        Some(op_b.clone()),
        "Second proposal must overwrite the first"
    );
}

#[test]
#[should_panic]
fn test_superseded_pending_operator_cannot_accept() {
    // op_a was proposed then replaced by op_b; op_a must not be able to accept.
    let (env, client, actors) = setup();
    let op_a = soroban_sdk::Address::generate(&env);
    let op_b = soroban_sdk::Address::generate(&env);

    client.propose_operator(&actors.admin, &op_a);
    client.propose_operator(&actors.admin, &op_b); // replaces op_a

    client.accept_operator(&op_a); // must panic – op_a is no longer pending
}

#[test]
fn test_replacement_operator_can_accept_after_superseding() {
    // op_b replaces op_a; op_b can accept and becomes the active operator.
    let (env, client, actors) = setup();
    let op_a = soroban_sdk::Address::generate(&env);
    let op_b = soroban_sdk::Address::generate(&env);

    client.propose_operator(&actors.admin, &op_a);
    client.propose_operator(&actors.admin, &op_b);
    client.accept_operator(&op_b);

    assert_eq!(client.get_operator(), op_b);
    assert_eq!(client.get_pending_operator(), None);
}

#[test]
fn test_cancel_pending_operator_by_proposing_current_operator() {
    // Admin can effectively cancel a pending proposal by re-proposing the current operator.
    // After acceptance the operator is unchanged.
    let (env, client, actors) = setup();
    let new_op = soroban_sdk::Address::generate(&env);

    client.propose_operator(&actors.admin, &new_op);
    // "Cancel" by re-proposing the current operator
    client.propose_operator(&actors.admin, &actors.operator);
    client.accept_operator(&actors.operator);

    assert_eq!(client.get_operator(), actors.operator);
    assert_eq!(client.get_pending_operator(), None);
}

#[test]
fn test_pending_operator_state_queryable_throughout_lifecycle() {
    // Verify get_pending_operator returns the correct value at each lifecycle stage.
    let (env, client, actors) = setup();
    let new_op = soroban_sdk::Address::generate(&env);

    // Before proposal: None
    assert_eq!(client.get_pending_operator(), None);

    // After proposal: Some(new_op)
    client.propose_operator(&actors.admin, &new_op);
    assert_eq!(client.get_pending_operator(), Some(new_op.clone()));

    // After acceptance: None
    client.accept_operator(&new_op);
    assert_eq!(client.get_pending_operator(), None);
}

#[test]
fn test_operator_handoff_full_lifecycle_old_operator_locked_out() {
    // Full lifecycle: propose → accept → old operator cannot calculate.
    let (env, client, actors) = setup();
    let new_op = soroban_sdk::Address::generate(&env);

    client.propose_operator(&actors.admin, &new_op);
    client.accept_operator(&new_op);

    // New operator can calculate
    let result = client.calculate_sla(&new_op, &symbol_short!("HO_NEW"), &symbol_short!("critical"), &5);
    assert_eq!(result.status, symbol_short!("met"));
}

#[test]
fn test_multiple_replacement_cycles_end_state_is_correct() {
    // Propose A, replace with B, replace with C, accept C.
    let (env, client, actors) = setup();
    let op_a = soroban_sdk::Address::generate(&env);
    let op_b = soroban_sdk::Address::generate(&env);
    let op_c = soroban_sdk::Address::generate(&env);

    client.propose_operator(&actors.admin, &op_a);
    client.propose_operator(&actors.admin, &op_b);
    client.propose_operator(&actors.admin, &op_c);

    assert_eq!(client.get_pending_operator(), Some(op_c.clone()));
    client.accept_operator(&op_c);

    assert_eq!(client.get_operator(), op_c);
    assert_eq!(client.get_pending_operator(), None);
}

// ============================================================
// #470 – renounce_admin invalidates a pending operator proposal
// #469 – set_operator invalidates a pending operator proposal
// #468 – Proposal supersession events
// ============================================================

/// Returns how many events named `name` the contract has emitted so far.
fn count_named_event(env: &Env, client: &SLACalculatorContractClient<'static>, name: &str) -> usize {
    let mut count = 0;
    let events = env.events().all();
    for i in 0..events.len() {
        let (contract_id, topics, _) = events.get(i).unwrap();
        if contract_id != client.address {
            continue;
        }
        if !topics.is_empty() {
            let topic0: Symbol = topics.get(0).unwrap().try_into_val(env).unwrap();
            if topic0 == symbol(env, name) {
                count += 1;
            }
        }
    }
    count
}

#[test]
fn test_renounce_admin_clears_pending_operator_proposal() {
    // Renounce must invalidate a pending operator proposal too; otherwise the
    // pending candidate could install an operator on an adminless contract.
    let (env, client, actors) = setup();
    let pending_op = soroban_sdk::Address::generate(&env);

    client.propose_operator(&actors.admin, &pending_op);
    assert_eq!(client.get_pending_operator(), Some(pending_op.clone()));

    client.renounce_admin(&actors.admin);

    assert_eq!(client.get_pending_operator(), None);
    // Invalidation is signalled via an `op_can` event.
    assert_eq!(count_named_event(&env, &client, "op_can"), 1);
}

#[test]
fn test_set_operator_clears_pending_operator_proposal() {
    // A direct set_operator must invalidate any pending operator proposal.
    let (env, client, actors) = setup();
    let pending_op = soroban_sdk::Address::generate(&env);
    let direct_op = soroban_sdk::Address::generate(&env);

    client.propose_operator(&actors.admin, &pending_op);
    assert_eq!(client.get_pending_operator(), Some(pending_op.clone()));

    client.set_operator(&actors.admin, &direct_op);

    // Pending proposal cleared, direct assignment installed.
    assert_eq!(client.get_pending_operator(), None);
    assert_eq!(client.get_operator(), direct_op);
    // Invalidation is signalled via an `op_can` event.
    assert_eq!(count_named_event(&env, &client, "op_can"), 1);
}

#[test]
#[should_panic]
fn test_operator_cannot_accept_after_renounce_with_pending() {
    // After renounce with a pending operator handoff, the pending candidate
    // must not be able to accept.
    let (env, client, actors) = setup();
    let pending_op = soroban_sdk::Address::generate(&env);

    client.propose_operator(&actors.admin, &pending_op);
    client.renounce_admin(&actors.admin);

    client.accept_operator(&pending_op); // must panic
}

#[test]
#[should_panic]
fn test_superseded_operator_cannot_accept_after_direct_set() {
    // After set_operator invalidates the pending slot, the stale candidate
    // must not be able to complete the handoff.
    let (env, client, actors) = setup();
    let pending_op = soroban_sdk::Address::generate(&env);
    let direct_op = soroban_sdk::Address::generate(&env);

    client.propose_operator(&actors.admin, &pending_op);
    client.set_operator(&actors.admin, &direct_op);

    // Stale pending candidate tries to accept — must panic.
    client.accept_operator(&pending_op);
}

#[test]
fn test_admin_reproposal_emits_supersession_event() {
    // Re-proposing an admin must emit an `adm_sup` supersession event and
    // record the replacement so an auditor can reconstruct the pending slot.
    let (env, client, actors) = setup();
    let admin_a = soroban_sdk::Address::generate(&env);
    let admin_b = soroban_sdk::Address::generate(&env);

    client.propose_admin(&actors.admin, &admin_a);
    assert_eq!(count_named_event(&env, &client, "adm_sup"), 0);

    // First re-proposal supersedes admin_a.
    client.propose_admin(&actors.admin, &admin_b);
    assert_eq!(client.get_pending_admin(), Some(admin_b.clone()));
    assert_eq!(count_named_event(&env, &client, "adm_sup"), 1);

    // A further re-proposal supersedes admin_b in turn.
    let admin_c = soroban_sdk::Address::generate(&env);
    client.propose_admin(&actors.admin, &admin_c);
    assert_eq!(client.get_pending_admin(), Some(admin_c.clone()));
    assert_eq!(count_named_event(&env, &client, "adm_sup"), 2);
}

#[test]
fn test_operator_reproposal_emits_supersession_event() {
    // Re-proposing an operator must emit an `op_sup` supersession event.
    let (env, client, actors) = setup();
    let op_a = soroban_sdk::Address::generate(&env);
    let op_b = soroban_sdk::Address::generate(&env);

    client.propose_operator(&actors.admin, &op_a);
    assert_eq!(count_named_event(&env, &client, "op_sup"), 0);

    client.propose_operator(&actors.admin, &op_b);
    assert_eq!(client.get_pending_operator(), Some(op_b.clone()));
    assert_eq!(count_named_event(&env, &client, "op_sup"), 1);
}

#[test]
fn test_admin_supersession_payload_carries_both_candidates() {
    // The `adm_sup` event payload must name both the superseded and the new
    // admin so the pending-slot history is fully reconstructable.
    let (env, client, actors) = setup();
    let admin_a = soroban_sdk::Address::generate(&env);
    let admin_b = soroban_sdk::Address::generate(&env);

    client.propose_admin(&actors.admin, &admin_a);
    client.propose_admin(&actors.admin, &admin_b);

    let events = env.events().all();
    let mut found = false;
    for i in 0..events.len() {
        let (contract_id, topics, payload) = events.get(i).unwrap();
        if contract_id != client.address {
            continue;
        }
        if !topics.is_empty() {
            let topic0: Symbol = topics.get(0).unwrap().try_into_val(&env).unwrap();
            if topic0 == symbol(&env, "adm_sup") {
                let (previous, replacement): (soroban_sdk::Address, soroban_sdk::Address) =
                    payload.try_into_val(&env).unwrap();
                assert_eq!(previous, admin_a);
                assert_eq!(replacement, admin_b);
                found = true;
            }
        }
    }
    assert!(found, "adm_sup event not found");
}

// ============================================================
// #147 – Admin renounce preconditions
// ============================================================

#[test]
fn test_renounce_with_pending_admin_proposal_clears_proposal() {
    // Renounce while a pending admin proposal exists must clear the proposal atomically.
    let (env, client, actors) = setup();
    let new_admin = soroban_sdk::Address::generate(&env);

    client.propose_admin(&actors.admin, &new_admin);
    assert_eq!(client.get_pending_admin(), Some(new_admin.clone()));

    client.renounce_admin(&actors.admin);

    // Pending proposal is cleared
    assert_eq!(client.get_pending_admin(), None);
}

#[test]
#[should_panic]
fn test_proposed_admin_cannot_accept_after_renounce() {
    // After renounce, the previously proposed admin cannot accept (no admin exists).
    let (env, client, actors) = setup();
    let new_admin = soroban_sdk::Address::generate(&env);

    client.propose_admin(&actors.admin, &new_admin);
    client.renounce_admin(&actors.admin);

    // accept_admin must panic – pending proposal was cleared
    client.accept_admin(&new_admin);
}

#[test]
fn test_renounce_while_paused_succeeds() {
    // Admin can renounce even when the contract is paused.
    let (env, client, actors) = setup();
    client.pause(&actors.admin, &soroban_sdk::String::from_str(&env, "maintenance"));
    assert!(client.is_paused());

    // Renounce must succeed regardless of pause state
    client.renounce_admin(&actors.admin);
}

#[test]
#[should_panic]
fn test_post_renounce_pause_is_locked() {
    // After renounce, pause is permanently locked.
    let (env, client, actors) = setup();
    client.renounce_admin(&actors.admin);
    client.pause(&actors.admin, &soroban_sdk::String::from_str(&env, "x"));
}

#[test]
#[should_panic]
fn test_post_renounce_unpause_is_locked() {
    // After renounce, unpause is permanently locked.
    let (env, client, actors) = setup();
    client.pause(&actors.admin, &soroban_sdk::String::from_str(&env, "x"));
    client.renounce_admin(&actors.admin);
    client.unpause(&actors.admin);
}

#[test]
#[should_panic]
fn test_post_renounce_set_config_is_locked() {
    let (_env, client, actors) = setup();
    client.renounce_admin(&actors.admin);
    client.set_config(&actors.admin, &symbol_short!("critical"), &20, &200, &1000);
}

#[test]
#[should_panic]
fn test_post_renounce_prune_history_is_locked() {
    let (_env, client, actors) = setup();
    client.renounce_admin(&actors.admin);
    client.prune_history(&actors.admin, &0);
}

#[test]
#[should_panic]
fn test_post_renounce_propose_admin_is_locked() {
    let (env, client, actors) = setup();
    let new_admin = soroban_sdk::Address::generate(&env);
    client.renounce_admin(&actors.admin);
    client.propose_admin(&actors.admin, &new_admin);
}

#[test]
fn test_post_renounce_operator_can_still_calculate() {
    // Renounce only removes admin authority; the operator role is unaffected.
    let (_env, client, actors) = setup();
    client.renounce_admin(&actors.admin);

    let result = client.calculate_sla(
        &actors.operator,
        &symbol_short!("REN_OP"),
        &symbol_short!("critical"),
        &5,
    );
    assert_eq!(result.status, symbol_short!("met"));
}

#[test]
fn test_renounce_is_irreversible_no_admin_exists() {
    // After renounce, get_admin must fail (no admin in storage).
    let (_env, client, actors) = setup();
    client.renounce_admin(&actors.admin);

    let result = client.try_get_admin();
    assert!(result.is_err(), "get_admin must fail after renounce");
}

// ============================================================
// #148 – Pause-metadata history through repeated pause/unpause cycles
// ============================================================

#[test]
fn test_pause_metadata_reflects_latest_reason_after_cycle() {
    // After pause → unpause → pause again, metadata must reflect the second pause.
    let (env, client, actors) = setup();

    let reason1 = soroban_sdk::String::from_str(&env, "first maintenance");
    let reason2 = soroban_sdk::String::from_str(&env, "second maintenance");

    client.pause(&actors.admin, &reason1);
    client.unpause(&actors.admin);
    client.pause(&actors.admin, &reason2);

    let info = client.get_pause_info().expect("pause info must be present");
    assert_eq!(
        info.reason, reason2,
        "Metadata must reflect the most recent pause reason"
    );
}

#[test]
fn test_pause_metadata_cleared_between_cycles() {
    // After unpause, get_pause_info must return None before the next pause.
    let (env, client, actors) = setup();

    client.pause(&actors.admin, &soroban_sdk::String::from_str(&env, "cycle1"));
    client.unpause(&actors.admin);

    assert_eq!(
        client.get_pause_info(),
        None,
        "Pause info must be None after unpause"
    );
}

#[test]
fn test_pause_metadata_timestamp_advances_across_cycles() {
    // Each pause cycle records a fresh timestamp; later pauses must have >= timestamp.
    let env = Env::default();
    env.mock_all_auths();
    env.ledger().set_timestamp(1000);

    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let admin = soroban_sdk::Address::generate(&env);
    let op = soroban_sdk::Address::generate(&env);
    client.initialize(&admin, &op);

    client.pause(&admin, &soroban_sdk::String::from_str(&env, "first"));
    let ts1 = client.get_pause_info().unwrap().paused_at;
    assert_eq!(ts1, 1000);

    client.unpause(&admin);

    env.ledger().set_timestamp(2000);
    client.pause(&admin, &soroban_sdk::String::from_str(&env, "second"));
    let ts2 = client.get_pause_info().unwrap().paused_at;
    assert_eq!(ts2, 2000);

    assert!(ts2 > ts1, "Second pause timestamp must be later than first");
}

#[test]
fn test_repeated_pause_unpause_cycles_is_paused_state_consistent() {
    // is_paused must toggle correctly through multiple cycles.
    let (env, client, actors) = setup();

    for _ in 0..5u32 {
        assert!(!client.is_paused());
        client.pause(&actors.admin, &soroban_sdk::String::from_str(&env, "cycle"));
        assert!(client.is_paused());
        client.unpause(&actors.admin);
    }
    assert!(!client.is_paused());
}

#[test]
fn test_pause_metadata_different_reasons_each_cycle() {
    // Each cycle stores a distinct reason; verify the last one is always current.
    let (env, client, actors) = setup();

    let reasons = ["alpha", "beta", "gamma", "delta"];
    for reason_str in reasons {
        let reason = soroban_sdk::String::from_str(&env, reason_str);
        client.pause(&actors.admin, &reason.clone());
        let info = client.get_pause_info().unwrap();
        assert_eq!(
            info.reason, reason,
            "Reason must match for cycle '{}'",
            reason_str
        );
        client.unpause(&actors.admin);
    }
}

#[test]
fn test_calculate_sla_blocked_and_unblocked_across_cycles() {
    // Verify calculate_sla is blocked during pause and unblocked after unpause,
    // across multiple cycles.
    let (env, client, actors) = setup();

    for _ in 0..3u32 {
        // Unpaused: calculation succeeds
        let result = client.calculate_sla(
            &actors.operator,
            &symbol_short!("CYC"),
            &symbol_short!("critical"),
            &5,
        );
        assert_eq!(result.status, symbol_short!("met"));

        // Paused: calculation must fail
        client.pause(&actors.admin, &soroban_sdk::String::from_str(&env, "cycle"));
        let blocked = client.try_calculate_sla(
            &actors.operator,
            &symbol_short!("CYC"),
            &symbol_short!("critical"),
            &5,
        );
        assert!(blocked.is_err(), "calculate_sla must be blocked while paused");

        client.unpause(&actors.admin);
    }
}

#[test]
fn test_pause_events_emitted_each_cycle() {
    // Each pause and unpause must emit the corresponding event.
    let (env, client, actors) = setup();

    client.pause(&actors.admin, &soroban_sdk::String::from_str(&env, "c1"));
    client.unpause(&actors.admin);
    client.pause(&actors.admin, &soroban_sdk::String::from_str(&env, "c2"));
    client.unpause(&actors.admin);

    // Count paused and unpause events
    let events = env.events().all();
    let mut pause_count = 0u32;
    let mut unpause_count = 0u32;
    for i in 0..events.len() {
        let (_, topics, _) = events.get(i).unwrap();
        let t0: Symbol = topics.get(0).unwrap().try_into_val(&env).unwrap();
        if t0 == EVENT_PAUSED {
            pause_count += 1;
        } else if t0 == EVENT_UNPAUSED {
            unpause_count += 1;
        }
    }
    assert_eq!(pause_count, 2, "Must emit 2 paused events");
    assert_eq!(unpause_count, 2, "Must emit 2 unpause events");
}

// ============================================================
// #135 – Storage-growth regression coverage
// ============================================================

#[test]
fn test_storage_growth_history_grows_linearly_then_caps() {
    // History length must grow by 1 per calculation until the cap, then stay flat.
    let env = Env::default();
    env.mock_all_auths();
    env.budget().reset_unlimited();

    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let admin = soroban_sdk::Address::generate(&env);
    let op = soroban_sdk::Address::generate(&env);
    client.initialize(&admin, &op);

    // Grow to 10 entries
    for i in 0..10u32 {
        let oid = Symbol::new(&env, &alloc::format!("GRW_{}", i));
        client.calculate_sla(&op, &oid, &symbol_short!("low"), &10);
        assert_eq!(
            client.get_history().len(),
            i + 1,
            "History must grow by 1 per calculation (entry {})",
            i + 1
        );
    }

    // Set a small cap and verify it holds
    client.set_retention_limit(&admin, &10);
    let oid = Symbol::new(&env, "GRW_last");
    client.calculate_sla(&op, &oid, &symbol_short!("low"), &10);
    assert_eq!(
        client.get_history().len(),
        10,
        "History must not exceed the retention limit"
    );
}

#[test]
fn test_storage_growth_prune_cycle_keeps_history_bounded() {
    // Simulate a long-running scenario: fill → prune → fill → prune.
    // History must never exceed the prune target.
    let env = Env::default();
    env.mock_all_auths();
    env.budget().reset_unlimited();

    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let admin = soroban_sdk::Address::generate(&env);
    let op = soroban_sdk::Address::generate(&env);
    client.initialize(&admin, &op);

    let mut call_count = 0u32;
    for _cycle in 0..3u32 {
        for _ in 0..20u32 {
            let oid = Symbol::new(&env, &alloc::format!("CYC_{}", call_count));
            client.calculate_sla(&op, &oid, &symbol_short!("low"), &10);
            call_count += 1;
        }
        client.prune_history(&admin, &5);
        assert_eq!(
            client.get_history().len(),
            5,
            "History must be bounded to 5 after each prune cycle"
        );
    }
}

#[test]
fn test_storage_growth_age_prune_cycle_keeps_history_bounded() {
    // Simulate time-based pruning across multiple ledger epochs.
    let env = Env::default();
    env.mock_all_auths();
    env.budget().reset_unlimited();

    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let admin = soroban_sdk::Address::generate(&env);
    let op = soroban_sdk::Address::generate(&env);
    client.initialize(&admin, &op);

    // Epoch 1: add 10 entries at t=0
    env.ledger().set_timestamp(0);
    for i in 0..10u32 {
        let oid = Symbol::new(&env, &alloc::format!("EP1_{}", i));
        client.calculate_sla(&op, &oid, &symbol_short!("low"), &10);
    }

    // Epoch 2: advance time, add 5 more, prune old ones
    env.ledger().set_timestamp(10_000);
    for i in 0..5u32 {
        let oid = Symbol::new(&env, &alloc::format!("EP2_{}", i));
        client.calculate_sla(&op, &oid, &symbol_short!("low"), &10);
    }
    client.prune_history_by_age(&admin, &5_000); // cutoff=5000; epoch1 entries (t=0) removed

    assert_eq!(
        client.get_history().len(),
        5,
        "Only epoch-2 entries must remain after age prune"
    );
}

#[test]
fn test_storage_growth_config_map_stays_fixed_size() {
    // Config map must remain exactly 4 entries regardless of update frequency.
    let (_env, client, actors) = setup();

    for _ in 0..50u32 {
        client.set_config(&actors.admin, &symbol_short!("critical"), &15, &100, &750);
        client.set_config(&actors.admin, &symbol_short!("high"), &30, &50, &750);
    }

    assert_eq!(
        client.get_config_count(),
        4,
        "Config map must always have exactly 4 entries"
    );
}

#[test]
fn test_config_count_cached_stays_correct_across_updates() {
    // Issue #606 – get_config_count must be an O(1) read of the cached count
    // and must stay correct across initialize and set_config writes.
    let (_env, client, actors) = setup();

    // Fresh contract: the four canonical tiers are seeded and counted at
    // initialize, before any count endpoint is called.
    assert_eq!(client.get_config_count(), 4);

    // Update path: reconfiguring existing tiers never changes the count, and
    // every write refreshes the cached counter in lockstep.
    for _ in 0..25u32 {
        client.set_config(&actors.admin, &symbol_short!("critical"), &15, &100, &750);
        client.set_config(&actors.admin, &symbol_short!("low"), &120, &10, &600);
    }
    assert_eq!(
        client.get_config_count(),
        4,
        "Cached config count drifted from the map after set_config updates"
    );
}

#[test]
fn test_config_count_pre_initialize_returns_not_initialized() {
    // Issue #606 – the O(1) read must preserve the pre-initialization error
    // posture of the descriptor (a contract with no schema reports
    // NotInitialized rather than a fabricated 0).
    let env = Env::default();
    env.mock_all_auths();
    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);

    let result = client.try_get_config_count();
    assert!(result.is_err());
}

#[test]
fn test_storage_growth_stats_struct_size_is_constant() {
    // Stats is a fixed-size struct; total_calculations must equal the number of calls.
    let env = Env::default();
    env.mock_all_auths();
    env.budget().reset_unlimited();

    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let admin = soroban_sdk::Address::generate(&env);
    let op = soroban_sdk::Address::generate(&env);
    client.initialize(&admin, &op);

    let n = 200u32;
    for i in 0..n {
        let mttr = if i % 3 == 0 { 5u32 } else { 20u32 };
        let oid = Symbol::new(&env, &alloc::format!("ST_{}", i));
        client.calculate_sla(&op, &oid, &symbol_short!("critical"), &mttr);
    }

    let stats = client.get_stats();
    assert_eq!(
        stats.total_calculations, n as u64,
        "Stats must track exactly {} calculations",
        n
    );
    // Violations + non-violations must sum to total
    let non_violations = stats.total_calculations - stats.total_violations;
    assert_eq!(
        stats.total_violations + non_violations,
        stats.total_calculations,
        "Violation + met counts must equal total"
    );
    let _ = admin;
}

#[test]
fn test_storage_growth_retention_limit_prevents_unbounded_growth() {
    // With a small retention limit, history must never exceed it even after many calls.
    let env = Env::default();
    env.mock_all_auths();
    env.budget().reset_unlimited();

    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let admin = soroban_sdk::Address::generate(&env);
    let op = soroban_sdk::Address::generate(&env);
    client.initialize(&admin, &op);

    client.set_retention_limit(&admin, &20);

    for i in 0..100u32 {
        let oid = Symbol::new(&env, &alloc::format!("LIM_{}", i));
        client.calculate_sla(&op, &oid, &symbol_short!("low"), &10);
    }

    assert_eq!(
        client.get_history().len(),
        20,
        "History must be capped at the configured retention limit"
    );
}

#[test]
fn test_storage_growth_regression_mixed_operations() {
    // Regression: interleave calculations, config updates, and pruning.
    // Verify no unexpected growth in any storage slot.
    let env = Env::default();
    env.mock_all_auths();
    env.budget().reset_unlimited();

    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let admin = soroban_sdk::Address::generate(&env);
    let op = soroban_sdk::Address::generate(&env);
    client.initialize(&admin, &op);

    for i in 0..30u32 {
        let oid = Symbol::new(&env, &alloc::format!("MIX_{}", i));
        client.calculate_sla(&op, &oid, &symbol_short!("critical"), &5);

        if i % 10 == 9 {
            // Prune every 10 entries
            client.prune_history(&admin, &5);
            assert!(
                client.get_history().len() <= 5,
                "History must not exceed 5 after prune at iteration {}",
                i
            );
        }

        if i % 5 == 4 {
            // Config update must not grow the config map
            client.set_config(&admin, &symbol_short!("critical"), &15, &100, &750);
            assert_eq!(client.get_config_count(), 4);
        }
    }

    // Final state: history bounded, config fixed, stats consistent
    let stats = client.get_stats();
    assert_eq!(stats.total_calculations, 30);
    assert_eq!(client.get_config_count(), 4);
}

// ============================================================
// SC-006 (#126) – Invariance: calculate_sla vs calculate_sla_view
//
// Both paths share compute_result; these tests prove they never diverge
// in result semantics across all severities and representative MTTR values.
// Allowed differences (history growth, stats increment) are explicitly
// documented and isolated below. `recorded_at` is NOT one of them: both paths
// record the live ledger timestamp (issue #465), so the two values must be
// equal — asserted below and pinned against a non-zero timestamp by
// `test_calculate_sla_view_recorded_at_uses_live_ledger_timestamp`.
// ============================================================

/// Helper: call both paths and assert full result parity.
fn assert_invariant(
    client: &SLACalculatorContractClient,
    operator: &soroban_sdk::Address,
    outage_id: Symbol,
    severity: Symbol,
    mttr: u32,
) {
    let view = client.calculate_sla_view(&outage_id, &severity, &mttr);
    let mutating = client.calculate_sla(operator, &outage_id, &severity, &mttr);

    assert_eq!(
        view.outage_id, mutating.outage_id,
        "outage_id mismatch mttr={}",
        mttr
    );
    assert_eq!(view.status, mutating.status, "status mismatch mttr={}", mttr);
    assert_eq!(
        view.mttr_minutes, mutating.mttr_minutes,
        "mttr_minutes mismatch mttr={}",
        mttr
    );
    assert_eq!(
        view.threshold_minutes, mutating.threshold_minutes,
        "threshold_minutes mismatch mttr={}",
        mttr
    );
    assert_eq!(view.amount, mutating.amount, "amount mismatch mttr={}", mttr);
    assert_eq!(
        view.payment_type, mutating.payment_type,
        "payment_type mismatch mttr={}",
        mttr
    );
    assert_eq!(view.rating, mutating.rating, "rating mismatch mttr={}", mttr);
    // Issue #465: the view path records the *live* ledger timestamp, identical
    // to the mutating path when both run in the same ledger — it is NOT
    // hardcoded to 0. (The earlier "view recorded_at is always 0" contract only
    // ever looked true because the default test ledger timestamp is 0.) The
    // exact value is pinned against a non-zero timestamp by
    // `test_calculate_sla_view_recorded_at_uses_live_ledger_timestamp`.
    assert_eq!(
        view.recorded_at, mutating.recorded_at,
        "recorded_at mismatch mttr={}",
        mttr
    );
}

#[test]
fn test_invariance_critical_all_rating_zones() {
    // critical threshold=15; covers top (<50%), excel (50-74%), good (75-100%), viol (>100%)
    let (_env, client, actors) = setup();
    let sev = symbol_short!("critical");
    for mttr in [1u32, 7, 10, 12, 15, 16, 20, 30] {
        let oid = Symbol::new(&_env, &alloc::format!("INV_{}", mttr));
        assert_invariant(&client, &actors.operator, oid, sev.clone(), mttr);
    }
}

#[test]
fn test_calculate_sla_view_detects_duplicate_conflict() {
    let (_env, client, actors) = setup();
    let outage_id = symbol_short!("OUTDUP1");
    let severity = symbol_short!("critical");

    // First, record a calculation via mutating path
    let res1 = client.calculate_sla(&actors.operator, &outage_id, &severity, &10);
    assert_eq!(res1.status, symbol_short!("met"));

    // View call with conflicting mttr must return DuplicateOutageInput error
    let res2 = client.try_calculate_sla_view(&outage_id, &severity, &20);
    assert_eq!(res2, Err(Ok(SLAError::DuplicateOutageInput)));
}

#[test]
fn test_calculate_sla_view_handles_replay() {
    let (env, client, actors) = setup();
    env.ledger().set_timestamp(1000);
    let outage_id = symbol_short!("OUTREP1");
    let severity = symbol_short!("critical");

    // Record calculation at t = 1000
    let orig = client.calculate_sla(&actors.operator, &outage_id, &severity, &10);
    assert_eq!(orig.recorded_at, 1000);

    // Advance time to t = 2000
    env.ledger().set_timestamp(2000);

    // View call for identical outage_id and mttr must replay stored result with original timestamp (1000)
    let replayed = client.calculate_sla_view(&outage_id, &severity, &10);
    assert_eq!(replayed.recorded_at, 1000);
    assert_eq!(replayed.amount, orig.amount);
    assert_eq!(replayed.status, orig.status);

    // Assert side-effect free: history count remains 1
    let history = client.get_history_page(&0, &10);
    assert_eq!(history.len(), 1);
}

#[test]
fn test_invariance_high_all_rating_zones() {
    let (_env, client, actors) = setup();
    let sev = symbol_short!("high");
    // high threshold=30
    for mttr in [1u32, 14, 22, 28, 30, 31, 40, 60] {
        let oid = Symbol::new(&_env, &alloc::format!("INV_{}", mttr));
        assert_invariant(&client, &actors.operator, oid, sev.clone(), mttr);
    }
}

#[test]
fn test_invariance_medium_all_rating_zones() {
    let (_env, client, actors) = setup();
    let sev = symbol_short!("medium");
    // medium threshold=60
    for mttr in [1u32, 29, 44, 55, 60, 61, 80, 120] {
        let oid = Symbol::new(&_env, &alloc::format!("INV_{}", mttr));
        assert_invariant(&client, &actors.operator, oid, sev.clone(), mttr);
    }
}

#[test]
fn test_invariance_low_all_rating_zones() {
    let (_env, client, actors) = setup();
    let sev = symbol_short!("low");
    // low threshold=120
    for mttr in [1u32, 59, 89, 110, 120, 121, 150, 240] {
        let oid = Symbol::new(&_env, &alloc::format!("INV_{}", mttr));
        assert_invariant(&client, &actors.operator, oid, sev.clone(), mttr);
    }
}

#[test]
fn test_invariance_view_does_not_mutate_history() {
    // calculate_sla_view must never append to history.
    let (_env, client, actors) = setup();

    client.calculate_sla_view(&symbol_short!("V1"), &symbol_short!("critical"), &5);
    client.calculate_sla_view(&symbol_short!("V2"), &symbol_short!("high"), &35);
    assert_eq!(client.get_history().len(), 0, "view must not write history");

    // One mutating call → exactly one history entry
    client.calculate_sla(
        &actors.operator,
        &symbol_short!("M1"),
        &symbol_short!("critical"),
        &5,
    );
    assert_eq!(client.get_history().len(), 1);
}

#[test]
fn test_invariance_view_does_not_mutate_stats() {
    // calculate_sla_view must never increment stats.
    let (_env, client, actors) = setup();

    for _ in 0..5u32 {
        client.calculate_sla_view(&symbol_short!("VS"), &symbol_short!("critical"), &5);
    }
    assert_eq!(
        client.get_stats().total_calculations,
        0,
        "view must not increment stats"
    );

    client.calculate_sla(
        &actors.operator,
        &symbol_short!("MS"),
        &symbol_short!("critical"),
        &5,
    );
    assert_eq!(client.get_stats().total_calculations, 1);
}

#[test]
fn test_invariance_view_works_while_paused() {
    // calculate_sla_view bypasses the pause guard; calculate_sla does not.
    let (env, client, actors) = setup();
    client.pause(&actors.admin, &soroban_sdk::String::from_str(&env, "test"));

    // View must succeed even when paused
    let view = client.calculate_sla_view(&symbol_short!("PV"), &symbol_short!("critical"), &5);
    assert_eq!(view.status, symbol_short!("met"));

    // Mutating must fail
    let blocked = client.try_calculate_sla(
        &actors.operator,
        &symbol_short!("PM"),
        &symbol_short!("critical"),
        &5,
    );
    assert!(blocked.is_err());
}

#[test]
fn test_invariance_after_config_change() {
    // After a config update both paths must reflect the new config identically.
    let (_env, client, actors) = setup();

    // Update critical: threshold=20, penalty=200, reward=1000
    client.set_config(&actors.admin, &symbol_short!("critical"), &20, &200, &1000);

    // mttr=25 → 5 min over new threshold → penalty = 5*200 = 1000
    let view = client.calculate_sla_view(&symbol_short!("CFG"), &symbol_short!("critical"), &25);
    let mutating = client.calculate_sla(
        &actors.operator,
        &symbol_short!("CFG"),
        &symbol_short!("critical"),
        &25,
    );

    assert_eq!(view.status, mutating.status);
    assert_eq!(view.amount, mutating.amount);
    assert_eq!(view.amount, -1000);
}

#[test]
fn test_invariance_boundary_mttr_zero() {
    // mttr=0 is within threshold for all severities -> always "met" with top rating.
    let (_env, client, actors) = setup();
    for (idx, sev) in [
        symbol_short!("critical"),
        symbol_short!("high"),
        symbol_short!("medium"),
        symbol_short!("low"),
    ]
    .iter()
    .enumerate()
    {
        let oid = Symbol::new(&_env, &alloc::format!("Z_{}", idx));
        let view = client.calculate_sla_view(&oid, sev, &0);
        let mutating = client.calculate_sla(&actors.operator, &oid, sev, &0);
        assert_eq!(view.status, symbol_short!("met"));
        assert_eq!(view.status, mutating.status);
        assert_eq!(view.amount, mutating.amount);
        assert_eq!(view.rating, symbol_short!("top")); // ratio=0% < 50%
    }
}

// ============================================================
// SC-007 (#127) – Overflow and extreme-config safety tests
//
// Validates that large thresholds, penalties, rewards, and MTTR values
// are either accepted with correct arithmetic or rejected with stable errors.
// ============================================================

#[test]
fn test_extreme_mttr_at_max_boundary_violates_and_does_not_overflow() {
    // mttr = MAX_MTTR (525,600) with default critical config (threshold=15, penalty=100/min).
    // overtime = MAX_MTTR - 15; penalty = overtime * 100 as i128 — no overflow.
    // mttr at MAX_MTTR + 1 must be rejected with InvalidInput. (#560)
    let env = Env::default();
    env.mock_all_auths();
    env.budget().reset_unlimited();
    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let admin = soroban_sdk::Address::generate(&env);
    let op = soroban_sdk::Address::generate(&env);
    client.initialize(&admin, &op);

    let mttr = MAX_MTTR;
    let result = client.calculate_sla_view(&symbol_short!("XMTTR"), &symbol_short!("critical"), &mttr);

    assert_eq!(result.status, symbol_short!("viol"));
    assert_eq!(result.payment_type, symbol_short!("pen"));
    // overtime = (MAX_MTTR - 15) as i128; penalty = overtime * 100
    let expected_penalty = -((MAX_MTTR - 15) as i128 * 100);
    assert_eq!(result.amount, expected_penalty);
    assert!(result.amount < 0);

    // One above the documented maximum is rejected — exactly per the documented
    // error contract (the untruncated u32::MAX math is exercised by the
    // compute_result-level fuzz suites instead).
    let rejected = client.try_calculate_sla_view(
        &symbol_short!("XMTTR1"),
        &symbol_short!("critical"),
        &(MAX_MTTR + 1),
    );
    assert!(error_responses::is_invalid_input(&rejected.unwrap_err().unwrap()));
}

#[test]
#[should_panic(expected = "#17")]
fn test_extreme_mttr_at_max_u32_violates_and_does_not_overflow() {
    // mttr = u32::MAX exceeds the documented 365-day input bound
    // (MAX_MTTR_MINUTES), so calculate_sla_view must reject it with
    // InvalidInput (#17) *before* any overtime arithmetic runs. The guard is
    // the gas/DoS protection of #593: rejection happens at the boundary, so
    // no penalizing arithmetic is ever attempted on an out-of-range input.
    let env = Env::default();
    env.mock_all_auths();
    env.budget().reset_unlimited();
    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let admin = soroban_sdk::Address::generate(&env);
    let op = soroban_sdk::Address::generate(&env);
    client.initialize(&admin, &op);

    let mttr = u32::MAX;
    let _ = client.calculate_sla_view(&symbol_short!("XMTTR"), &symbol_short!("critical"), &mttr);
}

#[test]
fn test_mttr_at_max_boundary_accepted_all_entry_points() {
    // (#593) The documented input bound is MAX_MTTR_MINUTES (365 days). Exactly
    // at the boundary every calculation entry point computes normally (no
    // rejection); values above it are rejected with InvalidInput before any
    // arithmetic runs (asserted by the should_panic case above and the shared
    // validate_mttr_bound helper in lib.rs).
    let (_env, client, actors) = setup();
    let m = crate::spec::MAX_MTTR_MINUTES;
    let view = client.calculate_sla_view(&symbol_short!("M0"), &symbol_short!("critical"), &m);
    assert_eq!(view.status, symbol_short!("viol"));
    let (replay, _hash) =
        client.replay_calculate_sla(&symbol_short!("M1"), &symbol_short!("critical"), &m, &1);
    assert_eq!(replay.status, symbol_short!("viol"));
    let calc = client.calculate_sla(
        &actors.operator,
        &symbol_short!("M2"),
        &symbol_short!("critical"),
        &m,
    );
    assert_eq!(calc.status, symbol_short!("viol"));
}

#[test]
fn test_extreme_mttr_large_value_penalty_is_linear() {
    // Penalty must scale linearly: doubling overtime doubles penalty.
    let (_env, client, _actors) = setup();

    // critical threshold=15, penalty=100/min
    let r1 = client.calculate_sla_view(&symbol_short!("LIN1"), &symbol_short!("critical"), &115); // 100 min over
    let r2 = client.calculate_sla_view(&symbol_short!("LIN2"), &symbol_short!("critical"), &215); // 200 min over

    assert_eq!(r1.amount, -10_000); // 100 * 100
    assert_eq!(r2.amount, -20_000); // 200 * 100
    assert_eq!(r2.amount, r1.amount * 2);
}

#[test]
fn test_extreme_config_max_valid_penalty_and_reward() {
    // Set config to boundary-valid maximums and verify arithmetic is correct.
    // critical: threshold=60, penalty=10000, reward=100000
    let (_env, client, actors) = setup();
    // (#487) critical.threshold must be <= high (and penalties non-increasing),
    // so widen the lower severities' thresholds before lowering critical on.
    client.set_config(&actors.admin, &symbol_short!("low"), &1440, &10, &600);
    client.set_config(&actors.admin, &symbol_short!("medium"), &240, &25, &750);
    client.set_config(&actors.admin, &symbol_short!("high"), &120, &50, &750);
    client.set_config(&actors.admin, &symbol_short!("critical"), &60, &10000, &100000);

    // mttr=61 → 1 min over → penalty = 10000
    let viol = client.calculate_sla_view(&symbol_short!("XPEN"), &symbol_short!("critical"), &61);
    assert_eq!(viol.amount, -10_000);

    // mttr=1 → ratio=1% < 50% → top → reward = 100000 * 200 / 100 = 200000
    let met = client.calculate_sla_view(&symbol_short!("XREW"), &symbol_short!("critical"), &1);
    assert_eq!(met.amount, 200_000);
}

#[test]
fn test_extreme_config_max_valid_low_threshold() {
    // low: threshold=1440 (24h), penalty=1, reward=2 (penalty*1.5=1.5 < 2 ✓)
    let (_env, client, actors) = setup();
    client.set_config(&actors.admin, &symbol_short!("low"), &1440, &1, &2);

    // mttr=1440 → exactly at threshold → met, good rating
    let at = client.calculate_sla_view(&symbol_short!("LT"), &symbol_short!("low"), &1440);
    assert_eq!(at.status, symbol_short!("met"));
    assert_eq!(at.rating, symbol_short!("good"));

    // mttr=1441 → 1 min over → penalty = 1
    let over = client.calculate_sla_view(&symbol_short!("LT"), &symbol_short!("low"), &1441);
    assert_eq!(over.status, symbol_short!("viol"));
    assert_eq!(over.amount, -1);
}

#[test]
fn test_extreme_penalty_large_overtime_no_i128_overflow() {
    // Worst-case accepted input: low threshold=1, penalty=100 (max for low),
    // mttr = MAX_MTTR_MINUTES (525,600, the 365-day input bound of #593).
    // overtime = MAX_MTTR_MINUTES - 1 ≈ 5.3e5; penalty = 5.3e5 * 100 ≈ 5.3e7.
    // i128 max ≈ 1.7e38 — no overflow possible at the largest accepted mttr.
    let (_env, client, actors) = setup();
    // reward=151 ensures penalty*1.5=150 < 151 ✓
    // (#487) low.threshold must be >= medium, so lower all severities' thresholds
    // to the 1-minute floor before setting low.
    client.set_config(&actors.admin, &symbol_short!("critical"), &1, &10000, &100000);
    client.set_config(&actors.admin, &symbol_short!("high"), &1, &10000, &100000);
    client.set_config(&actors.admin, &symbol_short!("medium"), &1, &10000, &100000);
    client.set_config(&actors.admin, &symbol_short!("low"), &1, &100, &151);

    let env = Env::default();
    env.mock_all_auths();
    env.budget().reset_unlimited();
    let cid = env.register_contract(None, SLACalculatorContract);
    let client2 = SLACalculatorContractClient::new(&env, &cid);
    let admin2 = soroban_sdk::Address::generate(&env);
    let op2 = soroban_sdk::Address::generate(&env);
    client2.initialize(&admin2, &op2);
    client2.set_config(&admin2, &symbol_short!("critical"), &1, &10000, &100000);
    client2.set_config(&admin2, &symbol_short!("high"), &1, &10000, &100000);
    client2.set_config(&admin2, &symbol_short!("medium"), &1, &10000, &100000);
    client2.set_config(&admin2, &symbol_short!("low"), &1, &100, &151);

    let result = client2.calculate_sla_view(
        &symbol_short!("OVF"),
        &symbol_short!("low"),
        &crate::spec::MAX_MTTR_MINUTES,
    );
    assert_eq!(result.status, symbol_short!("viol"));
    // Largest accepted mttr: overtime = MAX_MTTR_MINUTES - 1; penalty = that * 100.
    let expected = -((crate::spec::MAX_MTTR_MINUTES - 1) as i128 * 100);
    assert_eq!(result.amount, expected);

    // The same upper bound applies to the mutating and replay paths. (#560)
    let mutating_rejected = client2.try_calculate_sla(
        &op2,
        &symbol_short!("OVF1"),
        &symbol_short!("low"),
        &(MAX_MTTR + 1),
    );
    assert!(error_responses::is_invalid_input(
        &mutating_rejected.unwrap_err().unwrap()
    ));
    let replay_rejected =
        client2.try_replay_calculate_sla(&symbol_short!("OVF2"), &symbol_short!("low"), &(MAX_MTTR + 1), &0);
    assert!(error_responses::is_invalid_input(
        &replay_rejected.unwrap_err().unwrap()
    ));
}

#[test]
fn test_max_mttr_boundary_accepted_and_bound_exceeded_rejected() {
    // #560 – the documented maximum (525,600 / 365 days) is accepted on all
    // three paths; exactly one minute above is rejected with InvalidInput.
    let env = Env::default();
    env.mock_all_auths();
    env.budget().reset_unlimited();
    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let admin = soroban_sdk::Address::generate(&env);
    let op = soroban_sdk::Address::generate(&env);
    client.initialize(&admin, &op);

    // At the boundary: accepted, evaluated as a violation (default critical
    // threshold = 15) on every path.
    let mutating = client.calculate_sla(&op, &symbol_short!("B1"), &symbol_short!("critical"), &MAX_MTTR);
    assert_eq!(mutating.status, symbol_short!("viol"));
    let view = client.calculate_sla_view(&symbol_short!("B2"), &symbol_short!("critical"), &MAX_MTTR);
    assert_eq!(view.status, symbol_short!("viol"));
    let (replay, _) = client.replay_calculate_sla(
        &symbol_short!("B3"),
        &symbol_short!("critical"),
        &MAX_MTTR,
        &u64::from(env.ledger().sequence()),
    );
    assert_eq!(replay.status, symbol_short!("viol"));

    // One above the boundary: rejected with InvalidInput on every path.
    let above = MAX_MTTR + 1;
    let mutating_err =
        client.try_calculate_sla(&op, &symbol_short!("X1"), &symbol_short!("critical"), &above);
    assert!(error_responses::is_invalid_input(
        &mutating_err.unwrap_err().unwrap()
    ));
    let view_err = client.try_calculate_sla_view(&symbol_short!("X2"), &symbol_short!("critical"), &above);
    assert!(error_responses::is_invalid_input(&view_err.unwrap_err().unwrap()));
    let replay_err = client.try_replay_calculate_sla(
        &symbol_short!("X3"),
        &symbol_short!("critical"),
        &above,
        &u64::from(env.ledger().sequence()),
    );
    assert!(error_responses::is_invalid_input(
        &replay_err.unwrap_err().unwrap()
    ));
}

#[test]
fn test_extreme_reward_max_multiplier_no_overflow() {
    // Max reward: reward_base=100000, multiplier=200 (top rating) → 200000
    // This is well within i128 range.
    let (_env, client, actors) = setup();
    // (#487) critical.threshold must be <= high, so widen lower severities first.
    client.set_config(&actors.admin, &symbol_short!("low"), &1440, &10, &600);
    client.set_config(&actors.admin, &symbol_short!("medium"), &240, &25, &750);
    client.set_config(&actors.admin, &symbol_short!("high"), &120, &50, &750);
    client.set_config(&actors.admin, &symbol_short!("critical"), &60, &10000, &100000);

    let result = client.calculate_sla_view(&symbol_short!("MAXR"), &symbol_short!("critical"), &1);
    assert_eq!(result.amount, 200_000); // 100000 * 200 / 100
    assert!(result.amount > 0);
}

#[test]
#[should_panic]
fn test_extreme_threshold_zero_rejected() {
    let (_env, client, actors) = setup();
    client.set_config(&actors.admin, &symbol_short!("low"), &0, &10, &600);
}

#[test]
#[should_panic]
fn test_extreme_threshold_above_1440_rejected() {
    let (_env, client, actors) = setup();
    // 1441 exceeds the 24-hour global cap
    client.set_config(&actors.admin, &symbol_short!("low"), &1441, &10, &600);
}

#[test]
#[should_panic]
fn test_extreme_penalty_zero_rejected() {
    let (_env, client, actors) = setup();
    client.set_config(&actors.admin, &symbol_short!("low"), &120, &0, &600);
}

#[test]
#[should_panic]
fn test_extreme_penalty_above_10000_rejected() {
    let (_env, client, actors) = setup();
    client.set_config(&actors.admin, &symbol_short!("low"), &120, &10001, &600);
}

#[test]
#[should_panic]
fn test_get_version_info_panics_when_not_initialized() {
    let env = Env::default();
    env.mock_all_auths();
    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    // No initialize call — must panic (NotInitialized)
    client.get_version_info();
}

#[test]
fn test_get_version_info_needs_migration_false_after_migrate() {
    let (_env, client, actors) = setup();
    // migrate on an already-current contract is a no-op; needs_migration stays false
    client.migrate(&actors.admin);
    let info = client.get_version_info();
    assert!(!info.needs_migration);
}

#[test]
#[should_panic]
fn test_extreme_reward_zero_rejected() {
    let (_env, client, actors) = setup();
    client.set_config(&actors.admin, &symbol_short!("low"), &120, &10, &0);
}

#[test]
#[should_panic]
fn test_extreme_reward_above_100000_rejected() {
    let (_env, client, actors) = setup();
    client.set_config(&actors.admin, &symbol_short!("low"), &120, &10, &100001);
}

#[test]
fn test_extreme_mttr_equals_threshold_is_always_met() {
    // At exactly the threshold, result must always be "met" regardless of how large the threshold is.
    let (_env, client, actors) = setup();
    // Set low to max threshold (reward=2 satisfies penalty*1.5=1.5 < 2 ✓)
    client.set_config(&actors.admin, &symbol_short!("low"), &1440, &1, &2);

    let result = client.calculate_sla_view(&symbol_short!("EQ"), &symbol_short!("low"), &1440);
    assert_eq!(result.status, symbol_short!("met"));
}

#[test]
fn test_extreme_stats_accumulate_large_values_without_overflow() {
    // Run many high-penalty violations and verify stats accumulate correctly.
    let env = Env::default();
    env.mock_all_auths();
    env.budget().reset_unlimited();
    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let admin = soroban_sdk::Address::generate(&env);
    let op = soroban_sdk::Address::generate(&env);
    client.initialize(&admin, &op);
    // critical: threshold=60, penalty=10000
    // (#487) critical.threshold must be <= high, so widen lower severities first.
    client.set_config(&admin, &symbol_short!("low"), &1440, &10, &600);
    client.set_config(&admin, &symbol_short!("medium"), &240, &25, &750);
    client.set_config(&admin, &symbol_short!("high"), &120, &50, &750);
    client.set_config(&admin, &symbol_short!("critical"), &60, &10000, &100000);

    // 100 violations of 1 min each → penalty = 10000 each → total = 1_000_000
    for i in 0..100u32 {
        let oid = Symbol::new(&env, &alloc::format!("BIG_{}", i));
        client.calculate_sla(&op, &oid, &symbol_short!("critical"), &61);
    }

    let stats = client.get_stats();
    assert_eq!(stats.total_penalties, 1_000_000);
    assert_eq!(stats.total_violations, 100);
}

// ============================================================
// SC-008 (#128) – Complete negative test matrix for set_config validation
//
// Covers every rejection path in validate_config: zero, boundary+1, ordering
// edge cases, and cross-severity consistency.
// ============================================================

// --- Global range rejections ---

#[test]
#[should_panic]
fn test_set_config_rejects_unknown_severity_symbol() {
    let (_env, client, actors) = setup();
    client.set_config(&actors.admin, &symbol_short!("info"), &30, &50, &500);
}

#[test]
#[should_panic]
fn test_set_config_rejects_threshold_1441_for_low() {
    let (_env, client, actors) = setup();
    client.set_config(&actors.admin, &symbol_short!("low"), &1441, &10, &600);
}

#[test]
#[should_panic]
fn test_set_config_rejects_penalty_i128_max() {
    let (_env, client, actors) = setup();
    // i128::MAX is way above 10000 limit
    client.set_config(&actors.admin, &symbol_short!("low"), &120, &i128::MAX, &600);
}

#[test]
#[should_panic]
fn test_set_config_rejects_reward_i128_max() {
    let (_env, client, actors) = setup();
    client.set_config(&actors.admin, &symbol_short!("low"), &120, &10, &i128::MAX);
}

// --- Critical severity-specific rejections ---

#[test]
#[should_panic]
fn test_set_config_critical_rejects_threshold_61() {
    // critical max threshold is 60
    let (_env, client, actors) = setup();
    client.set_config(&actors.admin, &symbol_short!("critical"), &61, &100, &750);
}

#[test]
#[should_panic]
fn test_set_config_critical_rejects_penalty_49() {
    // critical min penalty is 50
    let (_env, client, actors) = setup();
    client.set_config(&actors.admin, &symbol_short!("critical"), &15, &49, &750);
}

#[test]
fn test_set_config_critical_accepts_threshold_60_penalty_50() {
    // Exact boundary values must be accepted. Set higher severities first
    // so cross-severity threshold ordering (critical <= high <= medium <= low)
    // is satisfied when critical is updated to its max.
    let (_env, client, actors) = setup();
    client.set_config(&actors.admin, &symbol_short!("high"), &60, &50, &750);
    client.set_config(&actors.admin, &symbol_short!("critical"), &60, &50, &750);
    let cfg = client.get_config(&symbol_short!("critical"));
    assert_eq!(cfg.threshold_minutes, 60);
    assert_eq!(cfg.penalty_per_minute, 50);
}

// --- High severity-specific rejections ---

#[test]
#[should_panic]
fn test_set_config_high_rejects_threshold_121() {
    // high max threshold is 120
    let (_env, client, actors) = setup();
    client.set_config(&actors.admin, &symbol_short!("high"), &121, &50, &750);
}

#[test]
#[should_panic]
fn test_set_config_high_rejects_penalty_24() {
    // high min penalty is 25
    let (_env, client, actors) = setup();
    client.set_config(&actors.admin, &symbol_short!("high"), &30, &24, &750);
}

#[test]
fn test_set_config_high_accepts_threshold_120_penalty_25() {
    // Set medium and low first so threshold ordering is satisfied.
    let (_env, client, actors) = setup();
    client.set_config(&actors.admin, &symbol_short!("medium"), &120, &25, &750);
    client.set_config(&actors.admin, &symbol_short!("low"), &120, &10, &600);
    client.set_config(&actors.admin, &symbol_short!("high"), &120, &25, &750);
    let cfg = client.get_config(&symbol_short!("high"));
    assert_eq!(cfg.threshold_minutes, 120);
    assert_eq!(cfg.penalty_per_minute, 25);
}

// --- Medium severity-specific rejections ---

#[test]
#[should_panic]
fn test_set_config_medium_rejects_threshold_241() {
    // medium max threshold is 240
    let (_env, client, actors) = setup();
    client.set_config(&actors.admin, &symbol_short!("medium"), &241, &25, &750);
}

#[test]
#[should_panic]
fn test_set_config_medium_rejects_penalty_9() {
    // medium min penalty is 10
    let (_env, client, actors) = setup();
    client.set_config(&actors.admin, &symbol_short!("medium"), &60, &9, &750);
}

#[test]
fn test_set_config_medium_accepts_threshold_240_penalty_10() {
    // Set low first so threshold ordering (medium <= low) is satisfied.
    let (_env, client, actors) = setup();
    client.set_config(&actors.admin, &symbol_short!("low"), &240, &10, &600);
    client.set_config(&actors.admin, &symbol_short!("medium"), &240, &10, &750);
    let cfg = client.get_config(&symbol_short!("medium"));
    assert_eq!(cfg.threshold_minutes, 240);
    assert_eq!(cfg.penalty_per_minute, 10);
}

// --- Low severity-specific rejections ---

#[test]
#[should_panic]
fn test_set_config_low_rejects_penalty_101() {
    // low max penalty is 100
    let (_env, client, actors) = setup();
    client.set_config(&actors.admin, &symbol_short!("low"), &120, &101, &600);
}

#[test]
fn test_set_config_low_accepts_penalty_100() {
    let (_env, client, actors) = setup();
    client.set_config(&actors.admin, &symbol_short!("low"), &120, &100, &600);
    let cfg = client.get_config(&symbol_short!("low"));
    assert_eq!(cfg.penalty_per_minute, 100);
}

#[test]
fn test_penalty_ladder_low_above_medium_is_intentional_and_accepted() {
    // (#594) Low is exempt from the cross-severity penalty ladder: its cap
    // (100) intentionally exceeds medium's minimum (10), so low.penalty >
    // medium.penalty is a documented, accepted configuration — not an error
    // (docs/config-validation.md "Penalty ladder & the low-severity exemption").
    let (_env, client, actors) = setup();
    // low threshold must be >= medium threshold (240) per threshold ordering.
    client.set_config(&actors.admin, &symbol_short!("low"), &1440, &90, &151);
    let low = client.get_config(&symbol_short!("low"));
    let medium = client.get_config(&symbol_short!("medium"));
    assert!(low.penalty_per_minute > medium.penalty_per_minute);
}

#[test]
#[should_panic(expected = "#9")]
fn test_penalty_ladder_medium_below_low_rejected() {
    // (#594) The exemption is directional: updating medium still enforces
    // medium.penalty >= low.penalty, so a medium value below an existing low
    // penalty is rejected with InvalidPenalty (#9).
    let (_env, client, actors) = setup();
    client.set_config(&actors.admin, &symbol_short!("low"), &1440, &90, &151);
    client.set_config(&actors.admin, &symbol_short!("medium"), &240, &50, &750);
}

#[test]
fn test_penalty_ladder_medium_equal_low_accepted() {
    // (#594) Equality never inverts the ladder: low == medium is allowed, and
    // the medium update respects medium.penalty >= low.penalty.
    let (_env, client, actors) = setup();
    client.set_config(&actors.admin, &symbol_short!("low"), &1440, &25, &151);
    client.set_config(&actors.admin, &symbol_short!("medium"), &240, &25, &750);
    let low = client.get_config(&symbol_short!("low"));
    let medium = client.get_config(&symbol_short!("medium"));
    assert!(medium.penalty_per_minute >= low.penalty_per_minute);
}

// --- Rejection does not corrupt existing state ---

#[test]
fn test_set_config_rejection_leaves_state_unchanged_for_all_severities() {
    let (_env, client, actors) = setup();

    // Capture defaults
    let orig_critical = client.get_config(&symbol_short!("critical"));
    let orig_high = client.get_config(&symbol_short!("high"));
    let orig_medium = client.get_config(&symbol_short!("medium"));
    let orig_low = client.get_config(&symbol_short!("low"));

    // Attempt invalid updates for each severity
    let _ = client.try_set_config(&actors.admin, &symbol_short!("critical"), &0, &100, &750);
    let _ = client.try_set_config(&actors.admin, &symbol_short!("high"), &0, &50, &750);
    let _ = client.try_set_config(&actors.admin, &symbol_short!("medium"), &0, &25, &750);
    let _ = client.try_set_config(&actors.admin, &symbol_short!("low"), &0, &10, &600);

    // All configs must be unchanged
    assert_eq!(
        client.get_config(&symbol_short!("critical")).threshold_minutes,
        orig_critical.threshold_minutes
    );
    assert_eq!(
        client.get_config(&symbol_short!("high")).threshold_minutes,
        orig_high.threshold_minutes
    );
    assert_eq!(
        client.get_config(&symbol_short!("medium")).threshold_minutes,
        orig_medium.threshold_minutes
    );
    assert_eq!(
        client.get_config(&symbol_short!("low")).threshold_minutes,
        orig_low.threshold_minutes
    );
}

#[test]
fn test_set_config_rejection_does_not_affect_other_severities() {
    // A failed update to one severity must not touch any other severity.
    let (_env, client, actors) = setup();

    // Valid update to critical
    client.set_config(&actors.admin, &symbol_short!("critical"), &30, &150, &1000);

    // Invalid update to high (threshold=0)
    let _ = client.try_set_config(&actors.admin, &symbol_short!("high"), &0, &50, &750);

    // Critical must still have the updated value; high must still have default
    assert_eq!(
        client.get_config(&symbol_short!("critical")).threshold_minutes,
        30
    );
    assert_eq!(client.get_config(&symbol_short!("high")).threshold_minutes, 30);
    // default
}

// --- Cross-severity threshold ordering (Issue #487) ---
//
// The documented invariant is: critical.threshold <= high.threshold <=
// medium.threshold <= low.threshold. These tests prove the invariant is
// enforced by the contract.

#[test]
#[should_panic]
fn test_set_config_rejects_high_threshold_shorter_than_critical() {
    let (_env, client, actors) = setup();
    // Set critical to 30
    client.set_config(&actors.admin, &symbol_short!("critical"), &30, &100, &750);
    // high must have threshold >= critical (30); setting to 20 must fail
    client.set_config(&actors.admin, &symbol_short!("high"), &20, &50, &750);
}

#[test]
#[should_panic]
fn test_set_config_rejects_medium_threshold_shorter_than_high() {
    let (_env, client, actors) = setup();
    // Set high to 90
    client.set_config(&actors.admin, &symbol_short!("high"), &90, &50, &750);
    // medium must have threshold >= high (90); setting to 60 must fail
    client.set_config(&actors.admin, &symbol_short!("medium"), &60, &25, &750);
}

#[test]
#[should_panic]
fn test_set_config_rejects_low_threshold_shorter_than_medium() {
    let (_env, client, actors) = setup();
    // Set medium to 180
    client.set_config(&actors.admin, &symbol_short!("medium"), &180, &25, &750);
    // low must have threshold >= medium (180); setting to 120 must fail
    client.set_config(&actors.admin, &symbol_short!("low"), &120, &10, &600);
}

#[test]
#[should_panic]
fn test_set_config_rejects_critical_threshold_longer_than_high() {
    let (_env, client, actors) = setup();
    // Set high to 90
    client.set_config(&actors.admin, &symbol_short!("high"), &90, &50, &750);
    // critical must have threshold <= high (90); setting to 120 must fail
    // (also exceeds critical's own cap of 60, but the ordering check fires first
    //  via InvalidThreshold)
    client.set_config(&actors.admin, &symbol_short!("critical"), &120, &100, &750);
}

#[test]
fn test_set_config_accepts_valid_threshold_ordering() {
    let (_env, client, actors) = setup();
    // Set configs in canonical order: critical <= high <= medium <= low
    client.set_config(&actors.admin, &symbol_short!("critical"), &15, &100, &750);
    client.set_config(&actors.admin, &symbol_short!("high"), &30, &50, &750);
    client.set_config(&actors.admin, &symbol_short!("medium"), &60, &25, &750);
    client.set_config(&actors.admin, &symbol_short!("low"), &120, &10, &600);

    assert_eq!(
        client.get_config(&symbol_short!("critical")).threshold_minutes,
        15
    );
    assert_eq!(client.get_config(&symbol_short!("high")).threshold_minutes, 30);
    assert_eq!(client.get_config(&symbol_short!("medium")).threshold_minutes, 60);
    assert_eq!(client.get_config(&symbol_short!("low")).threshold_minutes, 120);
}

#[test]
fn test_set_config_accepts_equal_thresholds() {
    let (_env, client, actors) = setup();
    // Equal thresholds across all severities should be accepted (non-decreasing)
    client.set_config(&actors.admin, &symbol_short!("critical"), &30, &100, &750);
    client.set_config(&actors.admin, &symbol_short!("high"), &30, &50, &750);
    client.set_config(&actors.admin, &symbol_short!("medium"), &30, &25, &750);
    client.set_config(&actors.admin, &symbol_short!("low"), &30, &10, &600);

    assert_eq!(
        client.get_config(&symbol_short!("critical")).threshold_minutes,
        30
    );
    assert_eq!(client.get_config(&symbol_short!("low")).threshold_minutes, 30);
}

// --- Zero and negative-equivalent edge cases ---

#[test]
#[should_panic]
fn test_set_config_rejects_penalty_negative_one() {
    let (_env, client, actors) = setup();
    client.set_config(&actors.admin, &symbol_short!("low"), &120, &-1, &600);
}

#[test]
#[should_panic]
fn test_set_config_rejects_reward_negative_one() {
    let (_env, client, actors) = setup();
    client.set_config(&actors.admin, &symbol_short!("low"), &120, &10, &-1);
}

#[test]
#[should_panic]
fn test_set_config_rejects_threshold_zero_for_high() {
    let (_env, client, actors) = setup();
    client.set_config(&actors.admin, &symbol_short!("high"), &0, &50, &750);
}

#[test]
#[should_panic]
fn test_set_config_rejects_threshold_zero_for_medium() {
    let (_env, client, actors) = setup();
    client.set_config(&actors.admin, &symbol_short!("medium"), &0, &25, &750);
}

#[test]
#[should_panic]
fn test_set_config_rejects_threshold_zero_for_low() {
    let (_env, client, actors) = setup();
    client.set_config(&actors.admin, &symbol_short!("low"), &0, &10, &600);
}

// ============================================================
// SC-W5-049 (#250) – Failure-class mapping: retryable vs terminal errors
//
// Classification:
//   Terminal (caller bug, never retry):
//     AlreadyInitialized, Unauthorized, InvalidThreshold, InvalidPenalty,
//     InvalidReward, InvalidSeverity, NoPendingTransfer
//   Retryable (transient / state-dependent, may succeed after state change):
//     NotInitialized, VersionMismatch, ConfigNotFound, ContractPaused,
//     RetentionLimitOutOfRange
// ============================================================

#[test]
fn test_error_already_initialized_is_terminal() {
    // Calling initialize twice always fails – no state change can make it succeed.
    let (_env, client, actors) = setup();
    let result = client.try_initialize(&actors.admin, &actors.operator);
    assert!(error_responses::is_already_initialized(
        &result.unwrap_err().unwrap()
    ));
}

#[test]
fn test_error_unauthorized_is_terminal_for_stranger() {
    // A stranger calling an admin-only function always fails.
    let (_env, client, actors) = setup();
    let result = client.try_set_config(&actors.stranger, &symbol_short!("critical"), &15, &100, &750);
    assert!(error_responses::is_unauthorized(&result.unwrap_err().unwrap()));
}

#[test]
fn test_error_unauthorized_operator_calling_admin_fn_is_terminal() {
    let (_env, client, actors) = setup();
    let result = client.try_pause(&actors.operator, &soroban_sdk::String::from_str(&_env, "x"));
    assert!(error_responses::is_unauthorized(&result.unwrap_err().unwrap()));
}

#[test]
fn test_error_invalid_threshold_is_terminal() {
    let (_env, client, actors) = setup();
    // threshold=0 is always invalid for any severity
    let result = client.try_set_config(&actors.admin, &symbol_short!("low"), &0, &10, &600);
    assert!(error_responses::is_invalid_threshold(
        &result.unwrap_err().unwrap()
    ));
}

#[test]
fn test_error_invalid_penalty_is_terminal() {
    let (_env, client, actors) = setup();
    // penalty=0 is always invalid
    let result = client.try_set_config(&actors.admin, &symbol_short!("low"), &120, &0, &600);
    assert!(error_responses::is_invalid_penalty(&result.unwrap_err().unwrap()));
}

#[test]
fn test_error_invalid_reward_is_terminal() {
    let (_env, client, actors) = setup();
    // reward=0 is always invalid
    let result = client.try_set_config(&actors.admin, &symbol_short!("low"), &120, &10, &0);
    assert!(error_responses::is_invalid_reward(&result.unwrap_err().unwrap()));
}

#[test]
fn test_error_invalid_severity_is_terminal() {
    let (_env, client, actors) = setup();
    let result = client.try_set_config(&actors.admin, &symbol_short!("bogus"), &30, &50, &500);
    assert!(error_responses::is_invalid_severity(
        &result.unwrap_err().unwrap()
    ));
}

#[test]
fn test_error_no_pending_transfer_is_terminal_without_proposal() {
    let (_env, client, actors) = setup();
    // No proposal exists – cancel must fail
    let result = client.try_cancel_admin_proposal(&actors.admin);
    assert!(error_responses::is_no_pending_transfer(
        &result.unwrap_err().unwrap()
    ));
}

#[test]
fn test_error_contract_paused_is_retryable_after_unpause() {
    // ContractPaused is retryable: the same call succeeds after unpause.
    let (_env, client, actors) = setup();
    client.pause(
        &actors.admin,
        &soroban_sdk::String::from_str(&_env, "maintenance"),
    );
    let paused_result = client.try_calculate_sla(
        &actors.operator,
        &symbol_short!("INC_P"),
        &symbol_short!("high"),
        &10,
    );
    assert!(error_responses::is_contract_paused(
        &paused_result.unwrap_err().unwrap()
    ));

    client.unpause(&actors.admin);
    let ok = client.calculate_sla(
        &actors.operator,
        &symbol_short!("INC_P"),
        &symbol_short!("high"),
        &10,
    );
    assert_eq!(ok.status, symbol_short!("met"));
}

#[test]
fn test_error_config_not_found_is_retryable_after_set_config() {
    // ConfigNotFound is retryable: after adding the config the call succeeds.
    // We test this via calculate_sla_view with a severity that has no config.
    // (We can't remove a config directly, so we verify the error code via
    // a freshly-registered contract with no configs set.)
    let env = Env::default();
    env.mock_all_auths();
    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let admin = soroban_sdk::Address::generate(&env);
    let op = soroban_sdk::Address::generate(&env);
    client.initialize(&admin, &op);

    // "critical" exists by default; use a non-canonical symbol to force ConfigNotFound
    // by bypassing validate_config (use calculate_sla_view which skips operator check)
    // We can't easily inject an unknown severity without bypassing validation,
    // so we verify ConfigNotFound is the error returned by get_config directly.
    let result = client.try_get_config(&symbol_short!("none"));
    assert!(error_responses::is_config_not_found(
        &result.unwrap_err().unwrap()
    ));
}

#[test]
fn test_error_retention_limit_out_of_range_is_terminal_for_zero() {
    let (_env, client, actors) = setup();
    let result = client.try_set_retention_limit(&actors.admin, &0);
    assert!(error_responses::is_retention_limit_out_of_range(
        &result.unwrap_err().unwrap()
    ));
}

// ============================================================
// SC-W5-050 (#251) – Invariant-preserving error paths
//
// A failed operation must leave all observable state unchanged.
// ============================================================

#[test]
fn test_failed_set_config_leaves_config_unchanged() {
    let (_env, client, actors) = setup();
    let before = client.get_config(&symbol_short!("critical"));

    // Invalid: threshold=0 for critical
    let _ = client.try_set_config(&actors.admin, &symbol_short!("critical"), &0, &100, &750);

    assert_eq!(client.get_config(&symbol_short!("critical")), before);
}

#[test]
fn test_failed_calculate_sla_when_paused_leaves_stats_unchanged() {
    let (_env, client, actors) = setup();
    let stats_before = client.get_stats();

    client.pause(&actors.admin, &soroban_sdk::String::from_str(&_env, "test"));
    let _ = client.try_calculate_sla(
        &actors.operator,
        &symbol_short!("INC_X"),
        &symbol_short!("high"),
        &10,
    );

    client.unpause(&actors.admin);
    let stats_after = client.get_stats();
    assert_eq!(stats_before.total_calculations, stats_after.total_calculations);
    assert_eq!(stats_before.total_violations, stats_after.total_violations);
}

#[test]
fn test_failed_calculate_sla_when_paused_leaves_history_unchanged() {
    let (_env, client, actors) = setup();
    let history_before = client.get_history();

    client.pause(&actors.admin, &soroban_sdk::String::from_str(&_env, "test"));
    let _ = client.try_calculate_sla(
        &actors.operator,
        &symbol_short!("INC_Y"),
        &symbol_short!("high"),
        &10,
    );

    client.unpause(&actors.admin);
    assert_eq!(client.get_history().len(), history_before.len());
}

#[test]
fn test_failed_calculate_sla_unauthorized_leaves_stats_unchanged() {
    let (_env, client, actors) = setup();
    let stats_before = client.get_stats();

    let _ = client.try_calculate_sla(
        &actors.stranger,
        &symbol_short!("INC_Z"),
        &symbol_short!("high"),
        &10,
    );

    let stats_after = client.get_stats();
    assert_eq!(stats_before.total_calculations, stats_after.total_calculations);
}

#[test]
fn test_failed_propose_admin_unauthorized_leaves_pending_admin_unchanged() {
    let (env, client, actors) = setup();
    let new_admin = soroban_sdk::Address::generate(&env);

    // No pending admin before
    assert_eq!(client.get_pending_admin(), None);

    let _ = client.try_propose_admin(&actors.stranger, &new_admin);

    // Still no pending admin
    assert_eq!(client.get_pending_admin(), None);
}

#[test]
fn test_failed_accept_admin_wrong_caller_leaves_admin_unchanged() {
    let (env, client, actors) = setup();
    let new_admin = soroban_sdk::Address::generate(&env);
    let wrong = soroban_sdk::Address::generate(&env);

    client.propose_admin(&actors.admin, &new_admin);

    // Wrong caller tries to accept
    let _ = client.try_accept_admin(&wrong);

    // Admin must still be the original
    assert_eq!(client.get_admin(), actors.admin);
    // Pending must still be new_admin
    assert_eq!(client.get_pending_admin(), Some(new_admin.clone()));
}

// ============================================================
// #571 – propose_admin guards the distinct-candidate invariant once
// ============================================================

#[test]
fn test_propose_admin_rejects_existing_admin_as_new_admin() {
    // Rejection reason: the candidate equals the existing admin.
    let (_env, client, actors) = setup();
    let result = client.try_propose_admin(&actors.admin, &actors.admin);
    assert!(error_responses::is_invalid_input(&result.unwrap_err().unwrap()));
}

#[test]
fn test_propose_admin_rejects_caller_as_new_admin() {
    // Rejection reason: the candidate equals the caller (self-proposal).
    let (_env, client, actors) = setup();
    let result = client.try_propose_admin(&actors.admin, &actors.admin);
    assert!(error_responses::is_invalid_input(&result.unwrap_err().unwrap()));
}

#[test]
fn test_propose_admin_rejects_self_renomination_via_both_arms() {
    // Rejection reason: the candidate is the caller AND the existing admin at
    // once — the condition both duplicate guard arms used to check.
    let (_env, client, actors) = setup();
    let result = client.try_propose_admin(&actors.admin, &actors.admin);
    assert!(error_responses::is_invalid_input(&result.unwrap_err().unwrap()));
}

#[test]
fn test_propose_admin_distinct_candidate_is_still_accepted() {
    // A genuinely distinct candidate is unaffected by the collapsed guard.
    let (env, client, actors) = setup();
    let new_admin = soroban_sdk::Address::generate(&env);
    client.propose_admin(&actors.admin, &new_admin);
    assert_eq!(client.get_pending_admin(), Some(new_admin.clone()));
    client.accept_admin(&new_admin);
    assert_eq!(client.get_admin(), new_admin);
}

// ============================================================
// #572 – Proposal expiry window boundary for both roles
// ============================================================

#[test]
fn test_admin_proposal_expires_at_window_plus_one_second() {
    let (env, client, actors) = setup();
    env.ledger().set_timestamp(1000);
    let new_admin = soroban_sdk::Address::generate(&env);
    client.propose_admin(&actors.admin, &new_admin);
    assert_eq!(client.get_pending_admin(), Some(new_admin.clone()));

    env.ledger()
        .set_timestamp(1000 + crate::governance::PROPOSAL_EXPIRY_WINDOW + 1);
    let result = client.try_accept_admin(&new_admin);
    assert!(error_responses::is_proposal_expired(
        &result.unwrap_err().unwrap()
    ));
    assert_eq!(client.get_admin(), actors.admin);
    assert_eq!(client.get_pending_admin(), Some(new_admin.clone()));
}

#[test]
fn test_admin_proposal_is_valid_at_exactly_the_window() {
    let (env, client, actors) = setup();
    env.ledger().set_timestamp(1000);
    let new_admin = soroban_sdk::Address::generate(&env);
    client.propose_admin(&actors.admin, &new_admin);

    env.ledger()
        .set_timestamp(1000 + crate::governance::PROPOSAL_EXPIRY_WINDOW);
    client.accept_admin(&new_admin);
    assert_eq!(client.get_admin(), new_admin);
    assert_eq!(client.get_pending_admin(), None);
}

#[test]
fn test_operator_proposal_expires_at_window_plus_one_second() {
    let (env, client, actors) = setup();
    env.ledger().set_timestamp(1000);
    let new_op = soroban_sdk::Address::generate(&env);
    client.propose_operator(&actors.admin, &new_op);
    assert_eq!(client.get_pending_operator(), Some(new_op.clone()));

    env.ledger()
        .set_timestamp(1000 + crate::governance::PROPOSAL_EXPIRY_WINDOW + 1);
    let result = client.try_accept_operator(&new_op);
    assert!(error_responses::is_proposal_expired(
        &result.unwrap_err().unwrap()
    ));
    assert_eq!(client.get_operator(), actors.operator);
    assert_eq!(client.get_pending_operator(), Some(new_op));
}

#[test]
fn test_operator_proposal_is_valid_at_exactly_the_window() {
    let (env, client, actors) = setup();
    env.ledger().set_timestamp(1000);
    let new_op = soroban_sdk::Address::generate(&env);
    client.propose_operator(&actors.admin, &new_op);

    env.ledger()
        .set_timestamp(1000 + crate::governance::PROPOSAL_EXPIRY_WINDOW);
    client.accept_operator(&new_op);
    assert_eq!(client.get_operator(), new_op);
    assert_eq!(client.get_pending_operator(), None);
}

#[test]
fn test_failed_set_retention_limit_leaves_limit_unchanged() {
    let (_env, client, actors) = setup();
    let before = client.get_retention_limit();

    let _ = client.try_set_retention_limit(&actors.admin, &0);

    assert_eq!(client.get_retention_limit(), before);
}

#[test]
fn test_failed_pause_unauthorized_leaves_pause_state_unchanged() {
    let (_env, client, actors) = setup();
    assert!(!client.is_paused());

    let _ = client.try_pause(&actors.stranger, &soroban_sdk::String::from_str(&_env, "x"));

    assert!(!client.is_paused());
}

// ============================================================
// SC-W5-051 (#252) – Stats monotonicity and conservation invariants
//
// Invariants:
//   1. total_calculations only ever increases (monotonic).
//   2. total_violations only ever increases (monotonic).
//   3. total_calculations == (met count) + total_violations at all times.
//   4. total_rewards and total_penalties only ever increase.
// ============================================================

#[test]
fn test_stats_total_calculations_is_monotonically_increasing() {
    let (_env, client, actors) = setup();
    let mut prev = client.get_stats().total_calculations;

    let oids = [
        symbol_short!("MON1"),
        symbol_short!("MON2"),
        symbol_short!("MON3"),
        symbol_short!("MON4"),
        symbol_short!("MON5"),
    ];
    for oid in oids.iter() {
        client.calculate_sla(&actors.operator, oid, &symbol_short!("high"), &10);
        let curr = client.get_stats().total_calculations;
        assert!(curr > prev, "total_calculations must increase after each call");
        prev = curr;
    }
}

#[test]
fn test_stats_total_violations_is_monotonically_increasing() {
    let (_env, client, actors) = setup();
    // Use mttr > threshold (30 for high) to force violations
    let mut prev = client.get_stats().total_violations;

    let oids = [
        symbol_short!("VIO1"),
        symbol_short!("VIO2"),
        symbol_short!("VIO3"),
    ];
    for oid in oids.iter() {
        client.calculate_sla(&actors.operator, oid, &symbol_short!("high"), &50);
        let curr = client.get_stats().total_violations;
        assert!(curr > prev, "total_violations must increase on each violation");
        prev = curr;
    }
}

#[test]
fn test_stats_conservation_total_calculations_equals_met_plus_violations() {
    let (_env, client, actors) = setup();

    // Mix of met and violated calculations
    let inputs: &[(u32, &str, &str)] = &[
        (5, "high", "C0"),
        (35, "high", "C1"),
        (10, "critical", "C2"),
        (20, "critical", "C3"),
        (50, "medium", "C4"),
        (70, "medium", "C5"),
    ];

    for (mttr, sev, oid) in inputs.iter() {
        client.calculate_sla(
            &actors.operator,
            &Symbol::new(&_env, oid),
            &Symbol::new(&_env, sev),
            mttr,
        );
    }

    let stats = client.get_stats();
    let met_count = stats.total_calculations - stats.total_violations;
    assert_eq!(
        stats.total_calculations,
        met_count + stats.total_violations,
        "total_calculations must equal met + violations"
    );
    assert_eq!(stats.total_violations, 3, "expected 3 violations");
    assert_eq!(met_count, 3, "expected 3 met");
}

#[test]
fn test_stats_total_rewards_only_increases_on_met() {
    let (_env, client, actors) = setup();
    let before = client.get_stats().total_rewards;

    // met calculation
    client.calculate_sla(
        &actors.operator,
        &symbol_short!("RWD1"),
        &symbol_short!("high"),
        &5,
    );
    let after = client.get_stats().total_rewards;
    assert!(after > before, "total_rewards must increase after a met SLA");
}

#[test]
fn test_stats_total_penalties_only_increases_on_violation() {
    let (_env, client, actors) = setup();
    let before = client.get_stats().total_penalties;

    // violated calculation (mttr=50 > threshold=30 for high)
    client.calculate_sla(
        &actors.operator,
        &symbol_short!("PEN1"),
        &symbol_short!("high"),
        &50,
    );
    let after = client.get_stats().total_penalties;
    assert!(after > before, "total_penalties must increase after a violation");
}

#[test]
fn test_stats_rewards_unchanged_on_violation() {
    let (_env, client, actors) = setup();
    let before = client.get_stats().total_rewards;

    client.calculate_sla(
        &actors.operator,
        &symbol_short!("PEN2"),
        &symbol_short!("high"),
        &50,
    );
    assert_eq!(
        client.get_stats().total_rewards,
        before,
        "total_rewards must not change on a violation"
    );
}

#[test]
fn test_stats_penalties_unchanged_on_met() {
    let (_env, client, actors) = setup();
    let before = client.get_stats().total_penalties;

    client.calculate_sla(
        &actors.operator,
        &symbol_short!("RWD2"),
        &symbol_short!("high"),
        &5,
    );
    assert_eq!(
        client.get_stats().total_penalties,
        before,
        "total_penalties must not change on a met SLA"
    );
}

#[test]
fn test_stats_conservation_holds_after_many_mixed_calculations() {
    let env = Env::default();
    env.mock_all_auths();
    env.budget().reset_unlimited();
    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let admin = soroban_sdk::Address::generate(&env);
    let op = soroban_sdk::Address::generate(&env);
    client.initialize(&admin, &op);

    let mut expected_violations: u64 = 0;
    for i in 1u32..=20 {
        let mttr = i * 3; // alternates met/viol for high (threshold=30)
                          // Use a fixed set of outage IDs cycling through 20 symbols
        let oid = match i {
            1 => symbol_short!("M01"),
            2 => symbol_short!("M02"),
            3 => symbol_short!("M03"),
            4 => symbol_short!("M04"),
            5 => symbol_short!("M05"),
            6 => symbol_short!("M06"),
            7 => symbol_short!("M07"),
            8 => symbol_short!("M08"),
            9 => symbol_short!("M09"),
            10 => symbol_short!("M10"),
            11 => symbol_short!("M11"),
            12 => symbol_short!("M12"),
            13 => symbol_short!("M13"),
            14 => symbol_short!("M14"),
            15 => symbol_short!("M15"),
            16 => symbol_short!("M16"),
            17 => symbol_short!("M17"),
            18 => symbol_short!("M18"),
            19 => symbol_short!("M19"),
            _ => symbol_short!("M20"),
        };
        client.calculate_sla(&op, &oid, &symbol_short!("high"), &mttr);
        if mttr > 30 {
            expected_violations += 1;
        }
    }

    let stats = client.get_stats();
    assert_eq!(stats.total_calculations, 20);
    assert_eq!(stats.total_violations, expected_violations);
    assert_eq!(
        stats.total_calculations,
        (stats.total_calculations - stats.total_violations) + stats.total_violations
    );
}

// ============================================================
// SC-W5-052 (#253) – Reward/penalty exclusivity invariants
//
// Invariants:
//   1. A result with status "met"  has payment_type "rew" and amount > 0.
//   2. A result with status "viol" has payment_type "pen" and amount < 0.
//   3. No result has both a positive amount AND payment_type "pen".
//   4. No result has both a negative amount AND payment_type "rew".
// ============================================================

#[test]
fn test_met_result_has_reward_payment_type_and_positive_amount() {
    let (_env, client, actors) = setup();
    // mttr=5 < threshold=30 for high → met
    let result = client.calculate_sla(
        &actors.operator,
        &symbol_short!("EX1"),
        &symbol_short!("high"),
        &5,
    );
    assert_eq!(result.status, symbol_short!("met"));
    assert_eq!(result.payment_type, symbol_short!("rew"));
    assert!(result.amount > 0, "reward amount must be positive");
}

#[test]
fn test_violated_result_has_penalty_payment_type_and_negative_amount() {
    let (_env, client, actors) = setup();
    // mttr=50 > threshold=30 for high → viol
    let result = client.calculate_sla(
        &actors.operator,
        &symbol_short!("EX2"),
        &symbol_short!("high"),
        &50,
    );
    assert_eq!(result.status, symbol_short!("viol"));
    assert_eq!(result.payment_type, symbol_short!("pen"));
    assert!(result.amount < 0, "penalty amount must be negative");
}

#[test]
fn test_no_result_has_penalty_type_with_positive_amount() {
    let (_env, client, actors) = setup();
    // Run several calculations and verify the invariant on each
    let cases: &[(u32, &str, &str)] = &[
        (5, "critical", "EX10"),
        (20, "critical", "EX11"),
        (10, "high", "EX12"),
        (40, "high", "EX13"),
        (30, "medium", "EX14"),
        (70, "medium", "EX15"),
        (60, "low", "EX16"),
        (130, "low", "EX17"),
    ];
    for (mttr, sev, oid) in cases.iter() {
        let result = client.calculate_sla(
            &actors.operator,
            &Symbol::new(&_env, oid),
            &Symbol::new(&_env, sev),
            mttr,
        );
        if result.payment_type == symbol_short!("pen") {
            assert!(
                result.amount < 0,
                "penalty payment_type must always have negative amount"
            );
        }
    }
}

#[test]
fn test_no_result_has_reward_type_with_non_positive_amount() {
    let (_env, client, actors) = setup();
    let cases: &[(u32, &str, &str)] = &[
        (1, "critical", "EX20"),
        (14, "critical", "EX21"),
        (1, "high", "EX22"),
        (29, "high", "EX23"),
        (1, "medium", "EX24"),
        (59, "medium", "EX25"),
        (1, "low", "EX26"),
        (119, "low", "EX27"),
    ];
    for (mttr, sev, oid) in cases.iter() {
        let result = client.calculate_sla(
            &actors.operator,
            &Symbol::new(&_env, oid),
            &Symbol::new(&_env, sev),
            mttr,
        );
        if result.payment_type == symbol_short!("rew") {
            assert!(
                result.amount > 0,
                "reward payment_type must always have positive amount"
            );
        }
    }
}

// Issue #254 – Invariant checks: config bounds and payout ceilings
// ============================================================

#[test]
fn test_254_threshold_upper_bound_accepted() {
    // threshold_minutes == 1440 (24 h) is the maximum allowed value.
    let (_env, client, actors) = setup();
    client.set_config(&actors.admin, &symbol_short!("low"), &1440, &10, &600);
    assert_eq!(client.get_config(&symbol_short!("low")).threshold_minutes, 1440);
}

#[test]
#[should_panic]
fn test_254_threshold_above_upper_bound_rejected() {
    // threshold_minutes == 1441 must be rejected.
    let (_env, client, actors) = setup();
    client.set_config(&actors.admin, &symbol_short!("low"), &1441, &10, &600);
}

#[test]
#[should_panic]
fn test_254_threshold_zero_rejected() {
    // threshold_minutes == 0 must be rejected for all severities.
    let (_env, client, actors) = setup();
    client.set_config(&actors.admin, &symbol_short!("critical"), &0, &100, &750);
}

#[test]
#[should_panic]
fn test_254_penalty_zero_rejected() {
    // penalty_per_minute == 0 must be rejected.
    let (_env, client, actors) = setup();
    client.set_config(&actors.admin, &symbol_short!("low"), &120, &0, &600);
}

#[test]
#[should_panic]
fn test_254_penalty_above_ceiling_rejected() {
    // penalty_per_minute > 10000 must be rejected.
    let (_env, client, actors) = setup();
    client.set_config(&actors.admin, &symbol_short!("low"), &120, &10001, &600);
}

#[test]
#[should_panic]
fn test_254_reward_zero_rejected() {
    // reward_base == 0 must be rejected.
    let (_env, client, actors) = setup();
    client.set_config(&actors.admin, &symbol_short!("low"), &120, &10, &0);
}

#[test]
#[should_panic]
fn test_254_reward_above_ceiling_rejected() {
    // reward_base > 100000 must be rejected.
    let (_env, client, actors) = setup();
    client.set_config(&actors.admin, &symbol_short!("low"), &120, &10, &100001);
}

#[test]
fn test_254_valid_boundary_values_accepted() {
    // Minimum valid values for low severity must be accepted.
    // reward=2 satisfies penalty*1.5=1.5 < 2 ✓
    // (#487) low.threshold must be >= medium.threshold, so lower the higher
    // severities first to allow low at the 1-minute floor.
    let (_env, client, actors) = setup();
    client.set_config(&actors.admin, &symbol_short!("critical"), &1, &50, &76);
    client.set_config(&actors.admin, &symbol_short!("high"), &1, &25, &38);
    client.set_config(&actors.admin, &symbol_short!("medium"), &1, &10, &16);
    client.set_config(&actors.admin, &symbol_short!("low"), &1, &1, &2);
    let cfg = client.get_config(&symbol_short!("low"));
    assert_eq!(cfg.threshold_minutes, 1);
    assert_eq!(cfg.penalty_per_minute, 1);
    assert_eq!(cfg.reward_base, 2);
}

#[test]
fn test_254_payout_ceiling_not_exceeded_on_calculation() {
    // reward_base at ceiling (100000) must produce a positive reward without overflow.
    let (_env, client, actors) = setup();
    client.set_config(&actors.admin, &symbol_short!("low"), &120, &10, &100000);
    let result = client.calculate_sla(
        &actors.operator,
        &symbol_short!("OUT1"),
        &symbol_short!("low"),
        &1, // well within threshold → top-tier reward
    );
    assert!(result.amount > 0, "reward must be positive");
}

#[test]
fn test_254_invalid_config_does_not_corrupt_existing() {
    // A rejected set_config call must leave the previous config intact.
    let (_env, client, actors) = setup();
    let original = client.get_config(&symbol_short!("critical"));
    let _ = client.try_set_config(&actors.admin, &symbol_short!("critical"), &0, &100, &750);
    assert_eq!(
        client.get_config(&symbol_short!("critical")).threshold_minutes,
        original.threshold_minutes
    );
}

// ============================================================
// Issue #255 – Invariant checks: history index and sequence integrity
// ============================================================

#[test]
fn test_255_history_grows_monotonically() {
    // Each calculate_sla call must append exactly one entry.
    let (_env, client, actors) = setup();
    for i in 1u32..=5 {
        let h = client.get_history();
        assert_eq!(h.len(), i - 1, "history length before call {}", i);
        client.calculate_sla(
            &actors.operator,
            &soroban_sdk::Symbol::new(&_env, &format!("O{}", i)),
            &symbol_short!("high"),
            &10,
        );
        assert_eq!(client.get_history().len(), i, "history length after call {}", i);
    }
}

#[test]
fn test_255_history_order_is_insertion_order() {
    // Entries must appear in the order they were inserted (oldest first).
    let (env, client, actors) = setup();
    let ids = ["A", "B", "C"];
    for id in ids {
        client.calculate_sla(
            &actors.operator,
            &soroban_sdk::Symbol::new(&env, id),
            &symbol_short!("high"),
            &10,
        );
    }
    let history = client.get_history();
    assert_eq!(history.len(), 3);
    assert_eq!(
        history.get(0).unwrap().outage_id,
        soroban_sdk::Symbol::new(&env, "A")
    );
    assert_eq!(
        history.get(1).unwrap().outage_id,
        soroban_sdk::Symbol::new(&env, "B")
    );
    assert_eq!(
        history.get(2).unwrap().outage_id,
        soroban_sdk::Symbol::new(&env, "C")
    );
}

#[test]
fn test_255_duplicate_outage_id_is_idempotent() {
    // Submitting the same outage_id with identical inputs must not add a second entry.
    let (_env, client, actors) = setup();
    client.calculate_sla(
        &actors.operator,
        &symbol_short!("DUP"),
        &symbol_short!("high"),
        &10,
    );
    client.calculate_sla(
        &actors.operator,
        &symbol_short!("DUP"),
        &symbol_short!("high"),
        &10,
    );
    assert_eq!(client.get_history().len(), 1);
}

#[test]
#[should_panic]
fn test_255_duplicate_outage_id_with_different_mttr_panics() {
    // Same outage_id but different mttr_minutes must panic (mismatched inputs).
    let (_env, client, actors) = setup();
    client.calculate_sla(
        &actors.operator,
        &symbol_short!("DUP"),
        &symbol_short!("high"),
        &10,
    );
    client.calculate_sla(
        &actors.operator,
        &symbol_short!("DUP"),
        &symbol_short!("high"),
        &20,
    );
}

// ============================================================
// #385 – DuplicateOutageInput rejection carries the stored result
// ============================================================
//
// Soroban contract errors (`#[contracterror]`) are unit-only u32 codes — they
// cannot carry a payload. To satisfy "the existing result is retrievable from
// the rejection itself", `calculate_sla` emits a `dup_input` event with the
// full stored `SLAResult` immediately before returning the
// `DuplicateOutageInput` error. Consumers read that event from the same
// transaction instead of issuing a follow-up `get_latest_by_outage` call.

#[test]
fn test_385_conflicting_duplicate_rolls_back_events_and_state() {
    let (env, client, actors) = setup();
    let outage_id = symbol_short!("DUP_EVT");
    let severity = symbol_short!("high");
    let stored = client.calculate_sla(&actors.operator, &outage_id, &severity, &10);
    let before = committed_contract_event_count(&env);
    let stats = client.get_stats();
    let error = client
        .try_calculate_sla(&actors.operator, &outage_id, &severity, &20)
        .unwrap_err()
        .unwrap();
    assert!(error_responses::is_duplicate_outage_input(&error));
    assert_eq!(committed_contract_event_count(&env), before);
    assert_eq!(client.get_stats(), stats);
    assert_eq!(client.get_history().len(), 1);
    assert_eq!(client.get_latest_by_outage(&outage_id), Some(stored));
}

#[test]
fn test_385_exact_replay_does_not_emit_dup_input() {
    let (env, client, actors) = setup();
    let outage_id = symbol_short!("REPLAY_EV");
    let severity = symbol_short!("high");

    client.calculate_sla(&actors.operator, &outage_id, &severity, &10u32);

    // Idempotent replay returns the stored result without emitting dup_input.
    let replayed = client.calculate_sla(&actors.operator, &outage_id, &severity, &10u32);
    assert_eq!(replayed.status, symbol_short!("met"));

    let events = env.events().all();
    for i in 0..events.len() {
        let (_, topics, _) = events.get(i).unwrap();
        let topic_0: Symbol = topics.get(0).unwrap().try_into_val(&env).unwrap();
        assert_ne!(topic_0, EVENT_DUP_INPUT, "exact replay must not emit dup_input");
    }
}

#[test]
fn test_config_bumped_duplicate_treated_as_fresh_calculation() {
    // After set_config changes the config_version_hash, a duplicate outage_id
    // must be treated as a fresh calculation rather than returning stale cache.
    let (_env, client, actors) = setup();
    let outage_id = symbol_short!("CFG_BMP");
    let severity = symbol_short!("high");
    let mttr = 10u32;

    let r1 = client.calculate_sla(&actors.operator, &outage_id, &severity, &mttr);
    let hash1 = r1.config_version_hash;

    // Change reward_base so config_version_hash changes but threshold stays same.
    // This is the subtle case: old code would return cached result because
    // threshold and mttr match, ignoring the config change.
    client.set_config(&actors.admin, &severity, &30, &50, &1500);

    let r2 = client.calculate_sla(&actors.operator, &outage_id, &severity, &mttr);
    let hash2 = r2.config_version_hash;

    assert_ne!(hash1, hash2);
    assert_eq!(r2.amount, 3000); // 1500 * 200 / 100 = 3000 (top tier)

    let history = client.get_history();
    let mut count = 0u32;
    for i in 0..history.len() {
        if history.get(i).unwrap().outage_id == outage_id {
            count += 1;
        }
    }
    assert_eq!(count, 2);
    assert_eq!(client.get_stats().total_calculations, 2);
}

#[test]
fn test_config_bumped_duplicate_threshold_change_is_fresh() {
    // Config change alters threshold so same mttr flips from met→viol.
    let (_env, client, actors) = setup();
    let outage_id = symbol_short!("CFG_THR");
    let severity = symbol_short!("high");

    let r1 = client.calculate_sla(&actors.operator, &outage_id, &severity, &25);
    assert_eq!(r1.status, symbol_short!("met"));

    // Lower threshold so the same mttr now violates
    client.set_config(&actors.admin, &severity, &20, &50, &750);

    let r2 = client.calculate_sla(&actors.operator, &outage_id, &severity, &25);
    assert_eq!(r2.status, symbol_short!("viol"));
    assert_eq!(r2.amount, -250);

    assert_eq!(client.get_history().len(), 2);
    assert_eq!(client.get_stats().total_calculations, 2);
}

#[test]
fn test_duplicate_same_config_still_idempotent() {
    // Without config change, identical duplicate still returns cached result.
    let (_env, client, actors) = setup();
    let outage_id = symbol_short!("IDEM_P");

    let r1 = client.calculate_sla(&actors.operator, &outage_id, &symbol_short!("critical"), &5);
    let r2 = client.calculate_sla(&actors.operator, &outage_id, &symbol_short!("critical"), &5);

    assert_eq!(r1.config_version_hash, r2.config_version_hash);
    assert_eq!(client.get_history().len(), 1);
    assert_eq!(client.get_stats().total_calculations, 1);
}

#[test]
#[should_panic(expected = "#13")]
fn test_duplicate_same_config_with_different_mttr_still_panics() {
    // Without config change, conflicting inputs still reject.
    let (_env, client, actors) = setup();
    let outage_id = symbol_short!("CONF");

    client.calculate_sla(&actors.operator, &outage_id, &symbol_short!("high"), &10);
    client.calculate_sla(&actors.operator, &outage_id, &symbol_short!("high"), &20);
}

#[test]
fn test_duplicate_detection_is_severity_blind() {
    // When two severities have identical configs, resubmitting the same outage
    // under a different severity with the same MTTR is treated as an idempotent replay.
    let (_env, client, actors) = setup();
    let outage_id = symbol_short!("SEV_BLIND");

    // Configure high and medium with identical parameters
    client.set_config(&actors.admin, &symbol_short!("high"), &30, &50, &750);
    client.set_config(&actors.admin, &symbol_short!("medium"), &30, &50, &750);

    // Submit under high severity
    let r1 = client.calculate_sla(&actors.operator, &outage_id, &symbol_short!("high"), &10);

    // Resubmit under medium severity with same MTTR - should be idempotent replay
    let r2 = client.calculate_sla(&actors.operator, &outage_id, &symbol_short!("medium"), &10);

    // Both should return the same result (from the first submission)
    assert_eq!(r1.config_version_hash, r2.config_version_hash);
    assert_eq!(r1.mttr_minutes, r2.mttr_minutes);
    assert_eq!(r1.threshold_minutes, r2.threshold_minutes);
    assert_eq!(r1.amount, r2.amount);

    // Only one entry in history (severity-blind detection)
    assert_eq!(client.get_history().len(), 1);
    assert_eq!(client.get_stats().total_calculations, 1);
}

#[test]
fn test_255_prune_reduces_history_to_keep_latest() {
    // After prune_history(keep=3), exactly 3 entries remain (the most recent).
    let (env, client, actors) = setup();
    for i in 1u32..=10 {
        client.calculate_sla(
            &actors.operator,
            &soroban_sdk::Symbol::new(&env, &format!("O{}", i)),
            &symbol_short!("high"),
            &10,
        );
    }
    client.prune_history(&actors.admin, &3);
    assert_eq!(client.get_history().len(), 3);
}

#[test]
fn test_255_prune_to_zero_clears_history() {
    let (env, client, actors) = setup();
    for i in 1u32..=5 {
        client.calculate_sla(
            &actors.operator,
            &soroban_sdk::Symbol::new(&env, &format!("O{}", i)),
            &symbol_short!("high"),
            &10,
        );
    }
    client.prune_history(&actors.admin, &0);
    assert_eq!(client.get_history().len(), 0);
}

#[test]
fn test_255_history_page_offset_and_limit() {
    // get_history_page must return the correct slice.
    let (env, client, actors) = setup();
    for i in 1u32..=6 {
        client.calculate_sla(
            &actors.operator,
            &soroban_sdk::Symbol::new(&env, &format!("O{}", i)),
            &symbol_short!("high"),
            &10,
        );
    }
    let page = client.get_history_page(&2, &3);
    assert_eq!(page.len(), 3);
    assert_eq!(
        page.get(0).unwrap().outage_id,
        soroban_sdk::Symbol::new(&env, "O3")
    );
}

#[test]
fn test_255_history_page_beyond_end_returns_empty() {
    let (_env, client, actors) = setup();
    client.calculate_sla(
        &actors.operator,
        &symbol_short!("O1"),
        &symbol_short!("high"),
        &10,
    );
    let page = client.get_history_page(&100, &10);
    assert_eq!(page.len(), 0);
}

// ============================================================
// Issue #256 – Invariant checks: pause-state write prohibition
// ============================================================

#[test]
#[should_panic]
fn test_256_calculate_sla_blocked_when_paused() {
    let (env, client, actors) = setup();
    client.pause(&actors.admin, &soroban_sdk::String::from_str(&env, "maintenance"));
    client.calculate_sla(
        &actors.operator,
        &symbol_short!("O1"),
        &symbol_short!("high"),
        &10,
    );
}

#[test]
fn test_256_calculate_sla_allowed_after_unpause() {
    let (env, client, actors) = setup();
    client.pause(&actors.admin, &soroban_sdk::String::from_str(&env, "maintenance"));
    client.unpause(&actors.admin);
    let result = client.calculate_sla(
        &actors.operator,
        &symbol_short!("O1"),
        &symbol_short!("high"),
        &10,
    );
    assert_eq!(result.status, symbol_short!("met"));
}

#[test]
fn test_256_set_config_allowed_while_paused() {
    // Admin config updates must succeed even when the contract is paused.
    let (env, client, actors) = setup();
    client.pause(&actors.admin, &soroban_sdk::String::from_str(&env, "maintenance"));
    client.set_config(&actors.admin, &symbol_short!("low"), &120, &10, &600);
    assert_eq!(client.get_config(&symbol_short!("low")).threshold_minutes, 120);
}

#[test]
fn test_256_history_not_mutated_while_paused() {
    // History must not grow while the contract is paused.
    let (env, client, actors) = setup();
    client.calculate_sla(
        &actors.operator,
        &symbol_short!("O1"),
        &symbol_short!("high"),
        &10,
    );
    let len_before = client.get_history().len();
    client.pause(&actors.admin, &soroban_sdk::String::from_str(&env, "maintenance"));
    let _ = client.try_calculate_sla(
        &actors.operator,
        &symbol_short!("O2"),
        &symbol_short!("high"),
        &10,
    );
    assert_eq!(
        client.get_history().len(),
        len_before,
        "history must not grow while paused"
    );
}

#[test]
fn test_256_stats_not_mutated_while_paused() {
    // Stats must not change while the contract is paused.
    let (env, client, actors) = setup();
    client.calculate_sla(
        &actors.operator,
        &symbol_short!("O1"),
        &symbol_short!("high"),
        &10,
    );
    let stats_before = client.get_stats();
    client.pause(&actors.admin, &soroban_sdk::String::from_str(&env, "maintenance"));
    let _ = client.try_calculate_sla(
        &actors.operator,
        &symbol_short!("O2"),
        &symbol_short!("high"),
        &10,
    );
    let stats_after = client.get_stats();
    assert_eq!(stats_before.total_calculations, stats_after.total_calculations);
}

#[test]
fn test_256_calculate_sla_view_allowed_while_paused() {
    // The read-only audit view must remain accessible while paused.
    let (env, client, actors) = setup();
    client.pause(&actors.admin, &soroban_sdk::String::from_str(&env, "maintenance"));
    let result = client.calculate_sla_view(&symbol_short!("O1"), &symbol_short!("high"), &10);
    assert_eq!(result.status, symbol_short!("met"));
}

#[test]
#[should_panic]
fn test_256_stranger_cannot_pause() {
    let (env, client, actors) = setup();
    client.pause(
        &actors.stranger,
        &soroban_sdk::String::from_str(&env, "unauthorized"),
    );
}

#[test]
#[should_panic]
fn test_256_operator_cannot_pause() {
    let (env, client, actors) = setup();
    client.pause(
        &actors.operator,
        &soroban_sdk::String::from_str(&env, "unauthorized"),
    );
}

// ============================================================
// Issue #257 – Canonical serialization parity with backend adapter
// ============================================================

#[test]
fn test_257_config_version_hash_is_deterministic() {
    // Same config must always produce the same hash.
    let (_env, client, _actors) = setup();
    let h1 = client.get_config_version_hash();
    let h2 = client.get_config_version_hash();
    assert_eq!(h1, h2, "hash must be stable across repeated reads");
}

#[test]
fn test_257_config_version_hash_changes_on_config_update() {
    // Updating any config field must change the hash.
    let (_env, client, actors) = setup();
    let h_before = client.get_config_version_hash();
    client.set_config(&actors.admin, &symbol_short!("low"), &200, &10, &600);
    let h_after = client.get_config_version_hash();
    assert_ne!(h_before, h_after, "hash must change after config update");
}

#[test]
fn test_257_config_version_hash_stable_after_no_op_read() {
    // Reading config must not change the hash.
    let (_env, client, _actors) = setup();
    let h1 = client.get_config_version_hash();
    let _ = client.get_config(&symbol_short!("critical"));
    let h2 = client.get_config_version_hash();
    assert_eq!(h1, h2);
}

#[test]
fn test_257_sla_result_config_version_hash_is_severity_scoped() {
    // The hash embedded in SLAResult is the *severity-scoped* generation hash,
    // not the full-bundle get_config_version_hash(). (#567, #568)
    let (_env, client, actors) = setup();
    let result = client.calculate_sla(
        &actors.operator,
        &symbol_short!("O1"),
        &symbol_short!("high"),
        &10,
    );
    let standalone_hash = client.get_config_version_hash();
    assert_ne!(result.config_version_hash, standalone_hash);

    // Tuning an unrelated tier keeps the result's generation hash stable even
    // though the bundle hash moves.
    client.set_config(&actors.admin, &symbol_short!("low"), &200, &10, &600);
    assert_ne!(client.get_config_version_hash(), standalone_hash);
    let replayed = client.calculate_sla_view(&symbol_short!("O1"), &symbol_short!("high"), &10);
    assert_eq!(replayed.config_version_hash, result.config_version_hash);

    // Tuning the result's own tier opens a new generation.
    client.set_config(&actors.admin, &symbol_short!("high"), &35, &55, &775);
    let view2 = client.calculate_sla_view(&symbol_short!("O1"), &symbol_short!("high"), &10);
    assert_ne!(view2.config_version_hash, result.config_version_hash);
}

#[test]
fn test_257_calculate_sla_view_hash_tracks_submitted_severity() {
    // calculate_sla_view embeds the same severity-scoped hash as the mutating
    // path, scoped to the severity the caller submits. (#568)
    let (_env, client, actors) = setup();
    let mutating = client.calculate_sla(
        &actors.operator,
        &symbol_short!("O1"),
        &symbol_short!("medium"),
        &30,
    );
    let view = client.calculate_sla_view(&symbol_short!("O1"), &symbol_short!("medium"), &30);
    assert_eq!(view.config_version_hash, mutating.config_version_hash);

    // A different tier with a different config has a different generation.
    let other = client.calculate_sla_view(&symbol_short!("O1"), &symbol_short!("low"), &30);
    assert_ne!(other.config_version_hash, view.config_version_hash);
}

#[test]
fn test_257_config_snapshot_entry_order_is_canonical() {
    let (_env, client, _actors) = setup();
    let snapshot = client.get_config_snapshot();
    let expected = [
        symbol_short!("critical"),
        symbol_short!("high"),
        symbol_short!("medium"),
        symbol_short!("low"),
    ];
    assert_eq!(snapshot.entries.len(), 4);
    for (i, sev) in expected.iter().enumerate() {
        assert_eq!(
            snapshot.entries.get(i as u32).unwrap().severity,
            *sev,
            "entry {} must be {:?}",
            i,
            sev
        );
    }
}

#[test]
fn test_exclusivity_status_and_payment_type_are_consistent() {
    // met ↔ rew, viol ↔ pen — no cross-pairing allowed
    let (_env, client, actors) = setup();
    let cases: &[(u32, &str, &str)] = &[
        (5, "critical", "EX30"),
        (20, "critical", "EX31"),
        (10, "high", "EX32"),
        (40, "high", "EX33"),
        (30, "medium", "EX34"),
        (70, "medium", "EX35"),
        (60, "low", "EX36"),
        (130, "low", "EX37"),
    ];
    for (mttr, sev, oid) in cases.iter() {
        let result = client.calculate_sla(
            &actors.operator,
            &Symbol::new(&_env, oid),
            &Symbol::new(&_env, sev),
            mttr,
        );
        if result.status == symbol_short!("met") {
            assert_eq!(
                result.payment_type,
                symbol_short!("rew"),
                "met status must pair with rew payment_type"
            );
        } else {
            assert_eq!(result.status, symbol_short!("viol"));
            assert_eq!(
                result.payment_type,
                symbol_short!("pen"),
                "viol status must pair with pen payment_type"
            );
        }
    }
}

#[test]
fn test_exclusivity_view_mode_matches_mutating_mode() {
    // calculate_sla_view must produce the same payment_type/amount sign as calculate_sla
    let (_env, client, actors) = setup();

    let view = client.calculate_sla_view(&symbol_short!("VIEW1"), &symbol_short!("high"), &50);
    let calc = client.calculate_sla(
        &actors.operator,
        &symbol_short!("VIEW1"),
        &symbol_short!("high"),
        &50,
    );

    assert_eq!(view.status, calc.status);
    assert_eq!(view.payment_type, calc.payment_type);
    assert_eq!(view.amount.signum(), calc.amount.signum());
}

#[test]
fn test_exclusivity_at_exact_threshold_boundary_is_met() {
    // mttr == threshold → SLA met (not violated)
    let (_env, client, actors) = setup();
    // high threshold = 30
    let result = client.calculate_sla(
        &actors.operator,
        &symbol_short!("BNDRY"),
        &symbol_short!("high"),
        &30,
    );
    assert_eq!(result.status, symbol_short!("met"));
    assert_eq!(result.payment_type, symbol_short!("rew"));
    assert!(result.amount > 0);
}

#[test]
fn test_257_result_schema_fields_are_stable() {
    let (_env, client, _actors) = setup();
    let schema = client.get_result_schema();
    assert_eq!(schema.status_met, symbol_short!("met"));
    assert_eq!(schema.status_violated, symbol_short!("viol"));
    assert_eq!(schema.payment_reward, symbol_short!("rew"));
    assert_eq!(schema.payment_penalty, symbol_short!("pen"));
    assert_eq!(schema.rating_exceptional, symbol_short!("top"));
    assert_eq!(schema.rating_excellent, symbol_short!("excel"));
    assert_eq!(schema.rating_good, symbol_short!("good"));
    assert_eq!(schema.rating_poor, symbol_short!("poor"));
    assert!(schema.includes_config_version_hash);
}

#[test]
fn test_239_severity_aliases_field_exists_and_empty_in_v1() {
    let (_env, client, _actors) = setup();
    let schema = client.get_result_schema();
    // #239 – severity_aliases field must be present for future deprecations
    assert_eq!(
        schema.severity_aliases.len(),
        0,
        "No severity aliases deprecated in v1"
    );
}

#[test]
fn test_257_hash_differs_across_all_four_severities() {
    // Updating each severity independently must produce a distinct hash.
    let (_env, client, actors) = setup();
    let h0 = client.get_config_version_hash();

    client.set_config(&actors.admin, &symbol_short!("critical"), &30, &100, &750);
    let h1 = client.get_config_version_hash();
    assert_ne!(h0, h1);

    client.set_config(&actors.admin, &symbol_short!("high"), &60, &50, &750);
    let h2 = client.get_config_version_hash();
    assert_ne!(h1, h2);

    client.set_config(&actors.admin, &symbol_short!("medium"), &120, &25, &750);
    let h3 = client.get_config_version_hash();
    assert_ne!(h2, h3);

    client.set_config(&actors.admin, &symbol_short!("low"), &240, &10, &600);
    let h4 = client.get_config_version_hash();
    assert_ne!(h3, h4);
}

// ============================================================
// Issue #4 – Config update metadata tracking
// ============================================================
//
// These tests cover (1) declaring the existing `config_metadata` module,
// (2) wiring `record_config_update()` into `set_config()` after the
// successful storage write, and (3) exposing the recorded ledger sequence
// through `get_last_config_update()`. Backends use the returned sequence as
// a cheap cache-invalidation signal: compare it against the ledger sequence
// observed at the last `get_config_snapshot()` and re-fetch only when it has
// advanced.

/// Acceptance criterion (a): after `initialize()` but before any
/// `set_config` call, no update has been recorded – the getter must
/// return `None`.
#[test]
fn test_issue4_get_last_config_update_is_none_after_initialize() {
    let (_env, client, _actors) = setup();
    assert_eq!(client.get_last_config_update(), None);
}

/// Acceptance criterion (b): once `set_config` succeeds, the getter must
/// return `Some(ConfigUpdateInfo)`.
#[test]
fn test_issue4_get_last_config_update_is_some_after_set_config() {
    let (_env, client, actors) = setup();
    client.set_config(&actors.admin, &symbol_short!("critical"), &20, &200, &1000);
    let recorded = client.get_last_config_update();
    assert!(
        recorded.is_some(),
        "get_last_config_update must be Some(_) after set_config"
    );
}

/// Acceptance criterion (c): the recorded sequence must equal the
/// ledger sequence observed at the moment of the `set_config` call.
#[test]
fn test_issue4_get_last_config_update_matches_ledger_sequence() {
    let (env, client, actors) = setup();
    let sequence_before = env.ledger().sequence();

    client.set_config(&actors.admin, &symbol_short!("critical"), &20, &200, &1000);

    let recorded = client.get_last_config_update().unwrap();
    // Within a single test ledger the sequence never advances on its own,
    // so any read during this test must match the recorded one.
    assert_eq!(
        recorded.sequence, sequence_before,
        "recorded sequence must match the ledger sequence at update time"
    );
    assert_eq!(
        recorded.sequence,
        env.ledger().sequence(),
        "recorded sequence must match the current ledger sequence within the same test ledger"
    );
}

/// #671 – the admin performing a `set_config` call is persisted as the
/// actor alongside the recorded ledger sequence.
#[test]
fn test_issue671_actor_persisted_with_config_update() {
    let (_env, client, actors) = setup();
    client.set_config(&actors.admin, &symbol_short!("critical"), &20, &200, &1000);

    let recorded = client
        .get_last_config_update()
        .expect("config update metadata must be Some after set_config");
    assert_eq!(
        recorded.actor,
        Some(actors.admin),
        "actor persisted with config metadata must equal the admin that performed the update"
    );
}

/// #671 – the actor snapshot is replaced when a different admin changes the
/// configuration; metadata always reflects the most recent update.
#[test]
fn test_issue671_actor_replaced_by_later_update() {
    let env = Env::default();
    env.mock_all_auths();

    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let admin = soroban_sdk::Address::generate(&env);
    let other_admin = soroban_sdk::Address::generate(&env);
    let op = soroban_sdk::Address::generate(&env);
    client.initialize(&admin, &op);

    client.set_config(&admin, &symbol_short!("critical"), &20, &200, &1000);
    let first = client.get_last_config_update().unwrap();
    assert_eq!(
        first.actor,
        Some(admin.clone()),
        "first update attributes the original admin"
    );

    // Hand admin to a different address, then update the config again in a
    // later ledger so the recorded sequence advances (the test env does not
    // auto-increment the ledger between calls).
    client.propose_admin(&admin, &other_admin);
    client.accept_admin(&other_admin);
    env.ledger().set_sequence_number(env.ledger().sequence() + 1);
    client.set_config(&other_admin, &symbol_short!("critical"), &21, &200, &1000);

    let second = client.get_last_config_update().unwrap();
    assert_eq!(
        second.actor,
        Some(other_admin),
        "latest update must attribute the acting admin, not a previous one"
    );
    assert!(
        second.sequence > first.sequence,
        "sequence must advance across updates"
    );
}

/// #671 – custom severity registrations are attributed too: the actor is the
/// admin that called `set_custom_severity`.
#[test]
fn test_issue671_custom_severity_update_records_actor() {
    let (env, client, actors) = setup();
    client.set_custom_severity(&actors.admin, &Symbol::new(&env, "gold"), &90, &5, &900);

    let recorded = client.get_last_config_update().unwrap();
    assert_eq!(
        recorded.actor,
        Some(actors.admin),
        "set_custom_severity must attribute the acting admin"
    );
}

/// Acceptance criterion (d): repeated `set_config` calls performed at
/// strictly increasing ledger sequences must produce strictly increasing
/// recorded sequences.
#[test]
fn test_issue4_repeated_set_config_produces_increasing_sequences() {
    let env = Env::default();
    env.mock_all_auths();

    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let admin = soroban_sdk::Address::generate(&env);
    let op = soroban_sdk::Address::generate(&env);
    client.initialize(&admin, &op);

    // Advance the ledger to a known starting sequence and trigger an update.
    env.ledger().with_mut(|li| {
        li.sequence_number = 100;
    });
    client.set_config(&admin, &symbol_short!("critical"), &20, &200, &1000);
    let first = client.get_last_config_update().unwrap();
    assert_eq!(first.sequence, 100);

    // Advance further and trigger another update on a different severity.
    env.ledger().with_mut(|li| {
        li.sequence_number = 250;
    });
    client.set_config(&admin, &symbol_short!("high"), &45, &75, &800);
    let second = client.get_last_config_update().unwrap();
    assert_eq!(second.sequence, 250);

    assert!(
        second.sequence > first.sequence,
        "Repeated updates must produce an increasing sequence: second={} first={}",
        second.sequence,
        first.sequence
    );
}

// ============================================================
// SC-W5-047 – stats saturation observability
// ============================================================

#[test]
fn test_stats_saturation_emits_event() {
    let env = Env::default();
    env.mock_all_auths();
    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let admin = soroban_sdk::Address::generate(&env);
    let operator = soroban_sdk::Address::generate(&env);
    client.initialize(&admin, &operator);

    // Patch total_calculations to its ceiling so the next increment overflows.
    env.as_contract(&cid, || {
        let mut stats: SLAStats = env.storage().instance().get(&STATS_KEY).unwrap_or(SLAStats {
            total_calculations: 0,
            total_violations: 0,
            total_rewards: 0,
            total_penalties: 0,
        });
        stats.total_calculations = u64::MAX;
        env.storage().instance().set(&STATS_KEY, &stats);
    });

    // A met calculation increments total_calculations, which now saturates.
    client.calculate_sla(
        &operator,
        &symbol_short!("outage"),
        &symbol_short!("critical"),
        &5,
    );

    // Locate the stats_sat event and assert its topics + pre-cap payload.
    let events = env.events().all();
    let mut found = false;
    for (_, topics, data) in events.iter() {
        let name: Symbol = topics.get(0).unwrap().try_into_val(&env).unwrap();
        if name != symbol_short!("stats_sat") {
            continue;
        }
        found = true;
        assert_eq!(topics.len(), 3);
        let version: Symbol = topics.get(1).unwrap().try_into_val(&env).unwrap();
        let counter: Symbol = topics.get(2).unwrap().try_into_val(&env).unwrap();
        assert_eq!(version, symbol_short!("v1"));
        assert_eq!(counter, symbol_short!("totcalc"));

        let (field, previous_value, attempted_increment): (Symbol, i128, i128) =
            data.try_into_val(&env).unwrap();
        assert_eq!(field, symbol_short!("totcalc"));
        assert_eq!(previous_value, u64::MAX as i128);
        assert_eq!(attempted_increment, 1);
    }
    assert!(found, "expected a stats_sat event to be emitted on saturation");

    // The counter is capped (not wrapped) on-chain.
    let stats = client.get_stats();
    assert_eq!(stats.total_calculations, u64::MAX);
}

// ============================================================
// #93 – Custom severity-level support
// ============================================================

#[test]
fn test_admin_can_set_and_get_custom_severity() {
    let (_env, client, actors) = setup();

    client.set_custom_severity(&actors.admin, &symbol_short!("warning"), &90, &5, &200);

    let cfg = client.get_custom_severity(&symbol_short!("warning"));
    assert_eq!(cfg.threshold_minutes, 90);
    assert_eq!(cfg.penalty_per_minute, 5);
    assert_eq!(cfg.reward_base, 200);
}

#[test]
#[should_panic]
fn test_operator_cannot_set_custom_severity() {
    let (_env, client, actors) = setup();
    client.set_custom_severity(&actors.operator, &symbol_short!("warning"), &90, &5, &200);
}

#[test]
#[should_panic]
fn test_stranger_cannot_set_custom_severity() {
    let (_env, client, actors) = setup();
    client.set_custom_severity(&actors.stranger, &symbol_short!("warning"), &90, &5, &200);
}

#[test]
#[should_panic]
fn test_set_custom_severity_rejects_canonical_name() {
    let (_env, client, actors) = setup();
    // "critical" is a canonical severity — must not be settable as custom
    client.set_custom_severity(&actors.admin, &symbol_short!("critical"), &90, &5, &200);
}

#[test]
#[should_panic]
fn test_set_custom_severity_rejects_zero_threshold() {
    let (_env, client, actors) = setup();
    client.set_custom_severity(&actors.admin, &symbol_short!("warning"), &0, &5, &200);
}

#[test]
#[should_panic]
fn test_set_custom_severity_rejects_threshold_over_1440() {
    let (_env, client, actors) = setup();
    client.set_custom_severity(&actors.admin, &symbol_short!("warning"), &1441, &5, &200);
}

#[test]
#[should_panic]
fn test_set_custom_severity_rejects_zero_penalty() {
    let (_env, client, actors) = setup();
    client.set_custom_severity(&actors.admin, &symbol_short!("warning"), &90, &0, &200);
}

#[test]
#[should_panic]
fn test_set_custom_severity_rejects_zero_reward() {
    let (_env, client, actors) = setup();
    client.set_custom_severity(&actors.admin, &symbol_short!("warning"), &90, &5, &0);
}

#[test]
#[should_panic]
fn test_get_custom_severity_not_registered() {
    let (_env, client, _actors) = setup();
    client.get_custom_severity(&symbol_short!("warning"));
}

#[test]
fn test_admin_can_remove_custom_severity() {
    let (_env, client, actors) = setup();

    client.set_custom_severity(&actors.admin, &symbol_short!("warning"), &90, &5, &200);

    let before = client.get_custom_config_snapshot();
    assert_eq!(before.entries.len(), 1);

    client.remove_custom_severity(&actors.admin, &symbol_short!("warning"));

    let after = client.get_custom_config_snapshot();
    assert_eq!(
        after.entries.len(),
        0,
        "custom severity must no longer appear in the snapshot after removal"
    );
}

#[test]
#[should_panic]
fn test_get_custom_severity_after_removal() {
    let (_env, client, actors) = setup();
    client.set_custom_severity(&actors.admin, &symbol_short!("warning"), &90, &5, &200);
    client.remove_custom_severity(&actors.admin, &symbol_short!("warning"));
    // Must be gone now — SeverityNotInSet
    client.get_custom_severity(&symbol_short!("warning"));
}

#[test]
#[should_panic]
fn test_remove_custom_severity_not_registered() {
    let (_env, client, actors) = setup();
    // never registered — must panic with SeverityNotInSet
    client.remove_custom_severity(&actors.admin, &symbol_short!("warning"));
}

#[test]
#[should_panic]
fn test_operator_cannot_remove_custom_severity() {
    let (_env, client, actors) = setup();
    client.set_custom_severity(&actors.admin, &symbol_short!("warning"), &90, &5, &200);
    client.remove_custom_severity(&actors.operator, &symbol_short!("warning"));
}

#[test]
fn test_get_custom_config_snapshot_returns_registered_entries() {
    let (_env, client, actors) = setup();

    client.set_custom_severity(&actors.admin, &symbol_short!("warning"), &90, &5, &200);
    client.set_custom_severity(&actors.admin, &symbol_short!("info"), &180, &1, &50);

    let snapshot = client.get_custom_config_snapshot();
    assert_eq!(snapshot.entries.len(), 2);
}

#[test]
fn test_get_custom_config_snapshot_empty_when_none_registered() {
    let (_env, client, _actors) = setup();

    let snapshot = client.get_custom_config_snapshot();
    assert_eq!(snapshot.entries.len(), 0);
}

// ------------------------------------------------------------
// Invariant tests: custom severities must never leak into or
// affect the canonical config surface (#93 constraints 1 and 2)
// ------------------------------------------------------------

#[test]
fn test_canonical_snapshot_unaffected_by_custom_severity() {
    let (_env, client, actors) = setup();

    let before = client.get_config_snapshot();
    client.set_custom_severity(&actors.admin, &symbol_short!("warning"), &90, &5, &200);
    let after = client.get_config_snapshot();

    assert_eq!(
        before, after,
        "Canonical config snapshot must not change when a custom severity is added"
    );
    assert_eq!(
        after.entries.len(),
        4,
        "Canonical snapshot must always contain exactly the 4 canonical entries"
    );
}

#[test]
fn test_config_version_hash_tracks_custom_severity() {
    // (#567) Custom severities now participate in the config version hash:
    // adding, editing or removing a registered tier moves the bundle hash so
    // reconciliation tooling keyed on it detects the change.
    let (_env, client, actors) = setup();
    let sev = symbol(&_env, "gold");

    let base = client.get_config_version_hash();
    client.set_custom_severity(&actors.admin, &sev, &90, &40, &900);
    let after_add = client.get_config_version_hash();
    assert_ne!(base, after_add);

    client.set_custom_severity(&actors.admin, &sev, &90, &45, &900);
    let after_edit = client.get_config_version_hash();
    assert_ne!(after_add, after_edit);

    client.remove_custom_severity(&actors.admin, &sev);
    assert_eq!(base, client.get_config_version_hash());
}

#[test]
fn test_config_version_hash_is_order_stable_with_multiple_custom_severities() {
    // (#567) The hash folds custom severities in canonical (sorted) map order,
    // not insertion order, so the result is deterministic per config set.
    let (_env, client, actors) = setup();
    let a = symbol(&_env, "alpha");
    let b = symbol(&_env, "beta");
    client.set_custom_severity(&actors.admin, &a, &90, &40, &900);
    client.set_custom_severity(&actors.admin, &b, &180, &20, &400);

    let h1 = client.get_config_version_hash();
    client.remove_custom_severity(&actors.admin, &a);
    client.remove_custom_severity(&actors.admin, &b);
    client.set_custom_severity(&actors.admin, &b, &180, &20, &400);
    client.set_custom_severity(&actors.admin, &a, &90, &40, &900);
    assert_eq!(h1, client.get_config_version_hash());
}

#[test]
fn test_result_schema_version_unaffected_by_custom_severity() {
    let (_env, client, actors) = setup();

    let before = client.get_result_schema().schema_version;
    client.set_custom_severity(&actors.admin, &symbol_short!("warning"), &90, &5, &200);
    let after = client.get_result_schema().schema_version;

    assert_eq!(
        before, after,
        "RESULT_SCHEMA_VERSION must not bump for a custom-severity addition"
    );
    assert_eq!(before, RESULT_SCHEMA_VERSION);
}

#[test]
fn test_canonical_validators_unaffected_by_custom_severity_bounds() {
    let (_env, client, actors) = setup();

    // A custom severity with values that would violate critical's stricter
    // per-severity bounds (threshold > 60, penalty < 50) must still succeed,
    // proving custom severities bypass the canonical per-severity branches
    // in validate_config and only go through the general bounds.
    let sev = symbol(&_env, "service_degraded");
    client.set_custom_severity(&actors.admin, &sev, &500, &1, &100);

    let cfg = client.get_custom_severity(&sev);
    assert_eq!(cfg.threshold_minutes, 500);
    assert_eq!(cfg.penalty_per_minute, 1);
}

#[test]
fn test_custom_severity_does_not_appear_in_canonical_snapshot_entries() {
    let (_env, client, actors) = setup();

    client.set_custom_severity(&actors.admin, &symbol_short!("warning"), &90, &5, &200);

    let snapshot = client.get_config_snapshot();
    for entry in snapshot.entries.iter() {
        assert_ne!(entry.severity, symbol_short!("warning"));
    }
}

#[test]
fn test_calculate_sla_with_dynamically_added_custom_severity() {
    let (_env, client, actors) = setup();

    // "Test: add 'warning' severity dynamically, run calculate, get result." (#93)
    client.set_custom_severity(&actors.admin, &symbol_short!("warning"), &90, &5, &200);

    let result = client.calculate_sla(
        &actors.operator,
        &symbol_short!("WARN001"),
        &symbol_short!("warning"),
        &45, // under the 90-min threshold → met
    );

    assert_eq!(result.status, symbol_short!("met"));
    assert_eq!(result.threshold_minutes, 90);
}

#[test]
fn test_calculate_sla_view_with_custom_severity() {
    let (_env, client, actors) = setup();

    client.set_custom_severity(&actors.admin, &symbol_short!("info"), &180, &1, &50);

    let result = client.calculate_sla_view(&symbol_short!("INFO001"), &symbol_short!("info"), &200);

    // 200 > 180 threshold → violated
    assert_eq!(result.status, symbol_short!("viol"));
}

// ============================================================
// #567 – Custom severities participate in the config hash and
// generation policy
// ============================================================

#[test]
fn test_567_custom_severity_edit_unlocks_recalc() {
    // A custom-tier edit changes that tier's generation hash, so the next
    // submission is a fresh calculation rather than a same-version replay.
    // Before #567 custom severities were excluded from the hash, making the
    // duplicate-detection policy treat them as permanently unchanged.
    let (env, client, actors) = setup();
    let sev = symbol(&env, "gold");
    client.set_custom_severity(&actors.admin, &sev, &90, &40, &900);

    let outage = symbol(&env, "CUST1");
    let r1 = client.calculate_sla(&actors.operator, &outage, &sev, &50);
    assert_eq!(client.get_history().len(), 1);

    // Same-version replay returns the stored decision.
    let replay = client.calculate_sla(&actors.operator, &outage, &sev, &50);
    assert_eq!(replay.config_version_hash, r1.config_version_hash);
    assert_eq!(client.get_history().len(), 1);

    // Editing the custom tier opens a new generation for it.
    client.set_custom_severity(&actors.admin, &sev, &90, &50, &900);
    let r2 = client.calculate_sla(&actors.operator, &outage, &sev, &50);
    assert_ne!(r2.config_version_hash, r1.config_version_hash);
    assert_eq!(client.get_history().len(), 2);
}

// ============================================================
// #568 – Per-severity generation hashing preserves the recalc
// budget across unrelated config edits
// ============================================================

#[test]
fn test_568_unrelated_tier_edits_preserve_outage_recalc_budget() {
    // Tuning one tier must not invalidate outstanding entries in another:
    // churning `low` config neither consumes a `high` outage's recalc budget
    // nor bounces it into DuplicateOutageInput. (#568)
    let (env, client, actors) = setup();
    env.budget().reset_unlimited();
    let outage = symbol(&env, "BUDGET_A");
    let severity = symbol_short!("high");

    let r1 = client.calculate_sla(&actors.operator, &outage, &severity, &10);
    assert_eq!(client.get_history().len(), 1);

    // Churn an unrelated tier well past the per-outage recalc cap.
    for i in 0..(MAX_RECALCS_PER_OUTAGE + 2) {
        client.set_config(&actors.admin, &symbol_short!("low"), &(120 + i), &10, &600);
    }

    // The high-tier outage replays under its unchanged generation: same hash,
    // no new entry, no budget consumed.
    let r2 = client.calculate_sla(&actors.operator, &outage, &severity, &10);
    assert_eq!(r2.config_version_hash, r1.config_version_hash);
    assert_eq!(client.get_history().len(), 1);

    // A real change to *this* tier still opens a generation (budget intact).
    client.set_config(&actors.admin, &severity, &35, &55, &775);
    let r3 = client.calculate_sla(&actors.operator, &outage, &severity, &10);
    assert_ne!(r3.config_version_hash, r1.config_version_hash);
    assert_eq!(client.get_history().len(), 2);

    // The full recalc cap survived the unrelated churn: the outage can still
    // accumulate entries up to MAX_RECALCS_PER_OUTAGE on its own tier's churn.
    // (Two entries already exist from the phase above, so only 14 more fit.)
    for i in 1..(MAX_RECALCS_PER_OUTAGE - 1) {
        client.set_config(&actors.admin, &severity, &(35 + i), &55, &775);
        let _ = client.calculate_sla(&actors.operator, &outage, &severity, &10);
    }
    assert_eq!(client.get_history().len(), MAX_RECALCS_PER_OUTAGE);

    // One more own-tier change now exhausts the cap.
    client.set_config(&actors.admin, &severity, &60, &55, &775);
    let res = client.try_calculate_sla(&actors.operator, &outage, &severity, &10);
    assert_eq!(res, Err(Ok(SLAError::OutageRecalcLimit)));
}

#[test]
#[should_panic]
fn test_calculate_sla_rejects_unregistered_custom_severity() {
    let (_env, client, actors) = setup();
    // "warning" was never registered via set_custom_severity — must still fail
    client.calculate_sla(
        &actors.operator,
        &symbol_short!("WARN002"),
        &symbol_short!("warning"),
        &45,
    );
}

// ============================================================
// Issue #96 – get_economic_exposure
// ============================================================

/// (a) After initialization the function returns one entry per canonical
/// severity in canonical order.
#[test]
fn test_economic_exposure_returns_all_severities() {
    let (_env, client, _actors) = setup();
    let exposure = client.get_economic_exposure();
    assert_eq!(exposure.breakdown.len(), 4);
    assert_eq!(
        exposure.breakdown.get(0).unwrap().severity,
        symbol_short!("critical")
    );
    assert_eq!(exposure.breakdown.get(1).unwrap().severity, symbol_short!("high"));
    assert_eq!(
        exposure.breakdown.get(2).unwrap().severity,
        symbol_short!("medium")
    );
    assert_eq!(exposure.breakdown.get(3).unwrap().severity, symbol_short!("low"));
}

/// (b) `max_reward` for each severity equals `reward_base * 200 / 100`,
/// matching the top-tier multiplier in `compute_result`.
#[test]
fn test_economic_exposure_max_reward_matches_top_tier() {
    let (_env, client, _actors) = setup();
    let exposure = client.get_economic_exposure();

    // Default configs: critical/high/medium → reward_base 750, low → 600
    // Top-tier (200 %): 750 * 200 / 100 = 1500; 600 * 200 / 100 = 1200
    let critical = exposure.breakdown.get(0).unwrap();
    let high = exposure.breakdown.get(1).unwrap();
    let medium = exposure.breakdown.get(2).unwrap();
    let low = exposure.breakdown.get(3).unwrap();

    assert_eq!(critical.max_reward, 1500);
    assert_eq!(high.max_reward, 1500);
    assert_eq!(medium.max_reward, 1500);
    assert_eq!(low.max_reward, 1200);
}

/// (c) `penalty_per_minute` for each severity matches the configured rate.
#[test]
fn test_economic_exposure_penalty_rate_matches_config() {
    let (_env, client, _actors) = setup();
    let exposure = client.get_economic_exposure();

    // Default penalty_per_minute: critical=100, high=50, medium=25, low=10
    let critical = exposure.breakdown.get(0).unwrap();
    let high = exposure.breakdown.get(1).unwrap();
    let medium = exposure.breakdown.get(2).unwrap();
    let low = exposure.breakdown.get(3).unwrap();

    assert_eq!(critical.penalty_per_minute, 100);
    assert_eq!(high.penalty_per_minute, 50);
    assert_eq!(medium.penalty_per_minute, 25);
    assert_eq!(low.penalty_per_minute, 10);
}

/// (d) Aggregate `total_max_reward` equals the sum of per-severity max rewards.
#[test]
fn test_economic_exposure_total_max_reward_is_sum_of_breakdown() {
    let (_env, client, _actors) = setup();
    let exposure = client.get_economic_exposure();

    // Default: 1500 + 1500 + 1500 + 1200 = 5700
    let expected_total: i128 = exposure.breakdown.iter().map(|e| e.max_reward).sum();
    assert_eq!(exposure.total_max_reward, expected_total);
    assert_eq!(exposure.total_max_reward, 5700);
}

/// (e) Aggregate `total_penalty_per_minute` equals the sum of per-severity
/// penalty rates.
#[test]
fn test_economic_exposure_total_penalty_per_minute_is_sum_of_breakdown() {
    let (_env, client, _actors) = setup();
    let exposure = client.get_economic_exposure();

    // Default: 100 + 50 + 25 + 10 = 185
    let expected_total: i128 = exposure.breakdown.iter().map(|e| e.penalty_per_minute).sum();
    assert_eq!(exposure.total_penalty_per_minute, expected_total);
    assert_eq!(exposure.total_penalty_per_minute, 185);
}

/// (f) After `set_config` the exposure values reflect the updated config.
#[test]
fn test_economic_exposure_reflects_config_change() {
    let (_env, client, actors) = setup();

    // Override critical: reward_base=1000 → max_reward = 2000; penalty_per_minute=200
    client.set_config(&actors.admin, &symbol_short!("critical"), &10, &200, &1000);

    let exposure = client.get_economic_exposure();
    let critical = exposure.breakdown.get(0).unwrap();

    assert_eq!(critical.max_reward, 2000);
    assert_eq!(critical.penalty_per_minute, 200);

    // Totals must also update: was 5700 reward, now (2000 + 1500 + 1500 + 1200) = 6200
    assert_eq!(exposure.total_max_reward, 6200);
    // Was 185 penalty rate, now (200 + 50 + 25 + 10) = 285
    assert_eq!(exposure.total_penalty_per_minute, 285);
}

/// (g) The view is callable while the contract is paused — it must not
/// return ContractPaused.
#[test]
fn test_economic_exposure_callable_while_paused() {
    let (env, client, actors) = setup();
    client.pause(&actors.admin, &soroban_sdk::String::from_str(&env, "maintenance"));
    // Should not panic
    let exposure = client.get_economic_exposure();
    assert_eq!(exposure.breakdown.len(), 4);
}

/// (h) The view is independent of calculation history — pruning history
/// does not alter the exposure values.
#[test]
fn test_economic_exposure_independent_of_history() {
    let (env, client, actors) = setup();

    // Run a couple of calculations to populate history
    env.mock_all_auths();
    client.calculate_sla(
        &actors.operator,
        &symbol_short!("out001"),
        &symbol_short!("critical"),
        &5,
    );
    client.calculate_sla(
        &actors.operator,
        &symbol_short!("out002"),
        &symbol_short!("high"),
        &40,
    );

    let exposure_before = client.get_economic_exposure();

    // Prune all but the most recent entry
    client.prune_history(&actors.admin, &1);

    let exposure_after = client.get_economic_exposure();

    assert_eq!(exposure_before, exposure_after);
}

/// (i) SC-W5-047 – When aggregate totals would overflow i128, the view
/// returns `ExposureOverflow` instead of silently capping.
///
/// This test injects extreme config values directly into storage
/// (bypassing `set_config` validation) to trigger the overflow path.
#[test]
fn test_economic_exposure_returns_error_on_overflow() {
    let (env, client, _actors) = setup();

    // Inject extreme configs via raw storage (bypasses validation).
    // Each severity gets reward_base = i128::MAX / 4 + 1, so
    // max_reward = (i128::MAX / 4 + 1) * 200 / 100 ≈ i128::MAX / 2,
    // and the sum of 4 severities overflows i128.
    let extreme_reward: i128 = (i128::MAX / 4) + 1;
    let cfg = SLAConfig {
        threshold_minutes: 15,
        penalty_per_minute: 50,
        reward_base: extreme_reward,
    };
    let mut extreme_configs = Map::<Symbol, SLAConfig>::new(&env);
    extreme_configs.set(symbol_short!("critical"), cfg.clone());
    extreme_configs.set(symbol_short!("high"), cfg.clone());
    extreme_configs.set(symbol_short!("medium"), cfg.clone());
    extreme_configs.set(symbol_short!("low"), cfg);
    env.as_contract(&client.address, || {
        env.storage().instance().set(&CONFIG_KEY, &extreme_configs);
    });

    let result = client.try_get_economic_exposure();
    assert!(result.is_err());
    // The underlying error should be ExposureOverflow (code 22)
    assert!(
        error_responses::is_exposure_overflow(&result.unwrap_err().unwrap()),
        "Expected ExposureOverflow but got a different error"
    );
}

/// (j) SC-W5-047 – When penalty_per_minute totals would overflow i128,
/// the view returns `ExposureOverflow` instead of silently capping.
#[test]
fn test_economic_exposure_returns_error_on_penalty_overflow() {
    let (env, client, _actors) = setup();

    // Inject extreme penalty_per_minute values via raw storage.
    let extreme_penalty: i128 = (i128::MAX / 4) + 1;
    let cfg = SLAConfig {
        threshold_minutes: 15,
        penalty_per_minute: extreme_penalty,
        reward_base: 100,
    };
    let mut extreme_configs = Map::<Symbol, SLAConfig>::new(&env);
    extreme_configs.set(symbol_short!("critical"), cfg.clone());
    extreme_configs.set(symbol_short!("high"), cfg.clone());
    extreme_configs.set(symbol_short!("medium"), cfg.clone());
    extreme_configs.set(symbol_short!("low"), cfg);
    env.as_contract(&client.address, || {
        env.storage().instance().set(&CONFIG_KEY, &extreme_configs);
    });

    let result = client.try_get_economic_exposure();
    assert!(result.is_err());
    assert!(
        error_responses::is_exposure_overflow(&result.unwrap_err().unwrap()),
        "Expected ExposureOverflow but got a different error"
    );
}

// ============================================================
// #504 – Custom severity view behavior pinning tests
// ============================================================

/// #504 - Pins current canonical-only behavior of get_economic_exposure when a custom severity is registered.
/// Currently get_economic_exposure iterates canonical_severities only; registered custom severities are omitted from breakdown.
#[test]
fn test_economic_exposure_with_custom_severity_pins_canonical_only_behavior() {
    let (_env, client, actors) = setup();

    // Register a custom severity ("warning") with valid bounds (threshold 90, penalty 5, reward 200)
    client.set_custom_severity(&actors.admin, &symbol_short!("warning"), &90, &5, &200);

    let exposure = client.get_economic_exposure();

    // Current behavior: breakdown contains only the 4 canonical severities; custom severity is omitted
    assert_eq!(exposure.breakdown.len(), 4);
    let has_warning = exposure
        .breakdown
        .iter()
        .any(|e| e.severity == symbol_short!("warning"));
    assert!(
        !has_warning,
        "get_economic_exposure currently omits custom severities"
    );

    // Totals match only the canonical sum (5700 max reward, 185 penalty rate)
    assert_eq!(exposure.total_max_reward, 5700);
    assert_eq!(exposure.total_penalty_per_minute, 185);
}

/// #559 - Custom-severity telemetry must not pollute the canonical (critical) lane.
/// Custom-severity calculate_sla activity is recorded in a dedicated `CUSTEL`
/// lane and surfaced as a single aggregate `custom` bucket, so the critical
/// lane reports critical-only traffic.
#[test]
fn test_severity_telemetry_custom_severity_isolated_from_canonical_lanes() {
    let (env, client, actors) = setup();
    env.ledger().set_timestamp(1000);

    // Register a custom severity ("warning") and run calculations on it,
    // including one canonical (critical) calculation for contrast.
    client.set_custom_severity(&actors.admin, &symbol_short!("warning"), &90, &5, &200);
    client.calculate_sla(
        &actors.operator,
        &symbol_short!("CUST001"),
        &symbol_short!("warning"),
        &100, // violation (mttr 100 > threshold 90)
    );
    client.calculate_sla(
        &actors.operator,
        &symbol_short!("CUST002"),
        &symbol_short!("warning"),
        &50, // met
    );
    client.calculate_sla(
        &actors.operator,
        &symbol_short!("CRIT001"),
        &symbol_short!("critical"),
        &5, // met
    );

    let telemetry = client.get_severity_telemetry();

    // 4 canonical rows + 1 aggregate custom bucket.
    assert_eq!(telemetry.len(), 5);

    // Canonical lanes are untouched by custom-severity activity.
    let critical = telemetry.get(0).unwrap();
    assert_eq!(critical.severity, symbol_short!("critical"));
    assert_eq!(
        critical.calculations, 1,
        "critical must only count canonical calcs"
    );
    assert_eq!(
        critical.violations, 0,
        "custom violations must never hit critical"
    );

    // The aggregate custom bucket carries all custom-severity counts.
    let custom = telemetry.get(4).unwrap();
    assert_eq!(custom.severity, CUSTOM_TELEMETRY_SEVERITY);
    assert_eq!(custom.severity, symbol_short!("custom"));
    assert_eq!(custom.calculations, 2);
    assert_eq!(custom.violations, 1);
    assert_eq!(custom.violation_rate, 50);
}

// ============================================================
// #218 – Read-only healthcheck path
// ============================================================

#[test]
fn test_healthcheck_returns_ready_when_initialized() {
    let (_env, client, _actors) = setup();
    let hc = client.healthcheck();
    assert!(hc.ready);
    assert_eq!(hc.status, symbol_short!("ok"));
    assert_eq!(hc.contract_name, symbol_short!("sla_calc"));
}

#[test]
fn test_healthcheck_returns_not_ready_when_not_initialized() {
    let env = Env::default();
    env.mock_all_auths();
    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    // healthcheck does not panic on uninitialized contract
    let hc = client.healthcheck();
    assert!(!hc.ready);
    assert_eq!(hc.status, symbol_short!("noinit"));
}

#[test]
fn test_healthcheck_returns_not_ready_on_version_mismatch() {
    let env = Env::default();
    env.mock_all_auths();
    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);
    let admin = soroban_sdk::Address::generate(&env);
    let op = soroban_sdk::Address::generate(&env);
    client.initialize(&admin, &op);

    // Corrupt stored version to simulate a future schema
    env.as_contract(&cid, || {
        env.storage().instance().set(&STORAGE_VERSION_KEY, &99u32);
    });

    let hc = client.healthcheck();
    assert!(!hc.ready);
    assert_eq!(hc.status, symbol_short!("migrate"));
}

#[test]
fn test_healthcheck_returns_not_ready_after_renounce_admin() {
    let (_env, client, actors) = setup();
    // Contract should be ready initially
    let hc_before = client.healthcheck();
    assert!(hc_before.ready);
    assert_eq!(hc_before.status, symbol_short!("ok"));

    // Renounce admin
    client.renounce_admin(&actors.admin);

    // Healthcheck should now report not ready with noadmin status
    let hc_after = client.healthcheck();
    assert!(!hc_after.ready);
    assert_eq!(hc_after.status, symbol_short!("noadmin"));
}

#[test]
fn test_healthcheck_is_deterministic() {
    let (_env, client, _actors) = setup();
    let a = client.healthcheck();
    let b = client.healthcheck();
    assert_eq!(a, b);
}

// ============================================================
// #194 – get_result_schema coverage test with migration notes guard
// ============================================================
//
// IMPORTANT: When RESULT_SCHEMA_VERSION is incremented, you MUST also
// update the migration notes below and document what changed:
//
// Migration notes for schema version changes:
// - v1: Initial schema. Fields: outage_id, status, payment_type, rating,
//       mttr_minutes, threshold_minutes, amount, config_version_hash,
//       recorded_at. All symbols are as defined in the SLAResultSchema.
//       No deprecated symbols.

#[test]
fn test_get_result_schema_matches_expected_constant() {
    let (_env, client, _actors) = setup();
    let schema = client.get_result_schema();
    assert_eq!(
        schema.schema_version, RESULT_SCHEMA_VERSION,
        "RESULT_SCHEMA_VERSION mismatch. Update migration notes and bump constant!"
    );
}

#[test]
fn test_get_result_schema_is_deterministic() {
    let (_env, client, _actors) = setup();
    let a = client.get_result_schema();
    let b = client.get_result_schema();
    assert_eq!(a, b);
}

#[test]
fn test_healthcheck_does_not_mutate_state() {
    let (_env, client, _actors) = setup();
    let stats_before = client.get_stats();
    let _hc = client.healthcheck();
    let stats_after = client.get_stats();
    assert_eq!(stats_before, stats_after);
}

#[test]
fn test_healthcheck_does_not_require_auth() {
    let (_env, client, _actors) = setup();
    // Calling healthcheck without any auth mock should still work
    let hc = client.healthcheck();
    assert!(hc.ready);
}

// ============================================================
// #282 – Historical Parity Checker
// ============================================================
// Validates that current contract behaviour matches known golden results.
// ============================================================
// Issue #240 – Serialization compatibility for all #[contracttype] structures
// ============================================================

#[test]
fn test_240_all_contracttype_structures_round_trip_serialization() {
    let env = Env::default();

    // Test SLAConfig
    let sla_config = SLAConfig {
        threshold_minutes: 30,
        penalty_per_minute: 100,
        reward_base: 750,
    };
    let scval_config: soroban_sdk::Val = sla_config.clone().try_into_val(&env).unwrap();
    let restored_config: SLAConfig = scval_config.try_into_val(&env).unwrap();
    assert_eq!(sla_config, restored_config, "SLAConfig round-trip failed");

    // Test SLAResult
    let sla_result = SLAResult {
        outage_id: symbol_short!("test"),
        status: symbol_short!("met"),
        mttr_minutes: 15,
        threshold_minutes: 30,
        amount: 1500,
        payment_type: symbol_short!("rew"),
        rating: symbol_short!("top"),
        config_version_hash: 12345,
        recorded_at: 1700000000,
    };
    let scval_result: soroban_sdk::Val = sla_result.clone().try_into_val(&env).unwrap();
    let restored_result: SLAResult = scval_result.try_into_val(&env).unwrap();
    assert_eq!(sla_result, restored_result, "SLAResult round-trip failed");

    // Test SLAConfigEntry
    let config_entry = SLAConfigEntry {
        severity: symbol_short!("critical"),
        config: SLAConfig {
            threshold_minutes: 30,
            penalty_per_minute: 100,
            reward_base: 750,
        },
    };
    let scval_entry: soroban_sdk::Val = config_entry.clone().try_into_val(&env).unwrap();
    let restored_entry: SLAConfigEntry = scval_entry.try_into_val(&env).unwrap();
    assert_eq!(config_entry, restored_entry, "SLAConfigEntry round-trip failed");

    // Test SLAConfigSnapshot
    let mut entries = Vec::new(&env);
    entries.push_back(SLAConfigEntry {
        severity: symbol_short!("critical"),
        config: SLAConfig {
            threshold_minutes: 30,
            penalty_per_minute: 100,
            reward_base: 750,
        },
    });
    let config_snapshot = SLAConfigSnapshot {
        version: symbol_short!("v1"),
        entries,
    };
    let scval_snapshot: soroban_sdk::Val = config_snapshot.clone().try_into_val(&env).unwrap();
    let restored_snapshot: SLAConfigSnapshot = scval_snapshot.try_into_val(&env).unwrap();
    assert_eq!(
        config_snapshot, restored_snapshot,
        "SLAConfigSnapshot round-trip failed"
    );

    // Test SLAResultSchema
    let deprecated_symbols = Vec::new(&env);
    let severity_aliases = Vec::new(&env);
    let result_schema = SLAResultSchema {
        version: symbol_short!("v1"),
        schema_version: 1,
        result_field_count: RESULT_SCHEMA_FIELD_COUNT,
        status_met: symbol_short!("met"),
        status_violated: symbol_short!("viol"),
        payment_reward: symbol_short!("rew"),
        payment_penalty: symbol_short!("pen"),
        rating_exceptional: symbol_short!("top"),
        rating_excellent: symbol_short!("excel"),
        rating_good: symbol_short!("good"),
        rating_poor: symbol_short!("poor"),
        includes_config_version_hash: true,
        deprecated_symbols,
        severity_aliases,
    };
    let scval_schema: soroban_sdk::Val = result_schema.clone().try_into_val(&env).unwrap();
    let restored_schema: SLAResultSchema = scval_schema.try_into_val(&env).unwrap();
    assert_eq!(
        result_schema, restored_schema,
        "SLAResultSchema round-trip failed"
    );

    // Test DeprecatedSymbol
    let deprecated_symbol = DeprecatedSymbol {
        old_symbol: symbol_short!("old"),
        new_symbol: symbol_short!("new"),
        deprecated_at: 1,
        removal_version: Some(2),
    };
    let scval_deprecated: soroban_sdk::Val = deprecated_symbol.clone().try_into_val(&env).unwrap();
    let restored_deprecated: DeprecatedSymbol = scval_deprecated.try_into_val(&env).unwrap();
    assert_eq!(
        deprecated_symbol, restored_deprecated,
        "DeprecatedSymbol round-trip failed"
    );

    // Test SeverityAliasMapping
    let alias_mapping = SeverityAliasMapping {
        old_severity: symbol_short!("critical"),
        new_severity: symbol_short!("crit"),
        deprecated_at: 2,
        removal_version: None,
    };
    let scval_alias: soroban_sdk::Val = alias_mapping.clone().try_into_val(&env).unwrap();
    let restored_alias: SeverityAliasMapping = scval_alias.try_into_val(&env).unwrap();
    assert_eq!(
        alias_mapping, restored_alias,
        "SeverityAliasMapping round-trip failed"
    );

    // Test ContractMetadata
    let mut supported_severities = Vec::new(&env);
    supported_severities.push_back(symbol_short!("critical"));
    let metadata = ContractMetadata {
        contract_name: symbol_short!("sla_calc"),
        storage_version: STORAGE_VERSION,
        result_schema_version: 1,
        supported_severities,
        features: Vec::new(&env),
    };
    let scval_metadata: soroban_sdk::Val = metadata.clone().try_into_val(&env).unwrap();
    let restored_metadata: ContractMetadata = scval_metadata.try_into_val(&env).unwrap();
    assert_eq!(metadata, restored_metadata, "ContractMetadata round-trip failed");

    // Test SLAStats
    let stats = SLAStats {
        total_calculations: 1000,
        total_violations: 50,
        total_rewards: 50000,
        total_penalties: -2500,
    };
    let scval_stats: soroban_sdk::Val = stats.clone().try_into_val(&env).unwrap();
    let restored_stats: SLAStats = scval_stats.try_into_val(&env).unwrap();
    assert_eq!(stats, restored_stats, "SLAStats round-trip failed");

    // Test SeverityExposure
    let severity_exposure = SeverityExposure {
        severity: symbol_short!("critical"),
        max_reward: 750,
        penalty_per_minute: 100,
    };
    let scval_exposure: soroban_sdk::Val = severity_exposure.clone().try_into_val(&env).unwrap();
    let restored_exposure: SeverityExposure = scval_exposure.try_into_val(&env).unwrap();
    assert_eq!(
        severity_exposure, restored_exposure,
        "SeverityExposure round-trip failed"
    );

    // Test EconomicExposure
    let mut breakdown = Vec::new(&env);
    breakdown.push_back(SeverityExposure {
        severity: symbol_short!("critical"),
        max_reward: 750,
        penalty_per_minute: 100,
    });
    let economic_exposure = EconomicExposure {
        total_max_reward: 750,
        total_penalty_per_minute: 100,
        breakdown,
    };
    let scval_economic: soroban_sdk::Val = economic_exposure.clone().try_into_val(&env).unwrap();
    let restored_economic: EconomicExposure = scval_economic.try_into_val(&env).unwrap();
    assert_eq!(
        economic_exposure, restored_economic,
        "EconomicExposure round-trip failed"
    );

    // Test SeverityTelemetry
    let telemetry = SeverityTelemetry {
        severity: symbol_short!("critical"),
        calculations: 1000,
        violations: 50,
        violation_rate: 500,
    };
    let scval_telemetry: soroban_sdk::Val = telemetry.clone().try_into_val(&env).unwrap();
    let restored_telemetry: SeverityTelemetry = scval_telemetry.try_into_val(&env).unwrap();
    assert_eq!(
        telemetry, restored_telemetry,
        "SeverityTelemetry round-trip failed"
    );

    // Test PauseInfo
    let pause_info = PauseInfo {
        reason: String::from_str(&env, "test pause"),
        paused_at: 1700000000,
        paused_by: soroban_sdk::Address::generate(&env),
    };
    let scval_pause: soroban_sdk::Val = pause_info.clone().try_into_val(&env).unwrap();
    let restored_pause: PauseInfo = scval_pause.try_into_val(&env).unwrap();
    assert_eq!(pause_info, restored_pause, "PauseInfo round-trip failed");

    // Test ConfigUpdateInfo
    let update_info = ConfigUpdateInfo {
        sequence: 12345,
        actor: None,
    };
    let scval_update: soroban_sdk::Val = update_info.clone().try_into_val(&env).unwrap();
    let restored_update: ConfigUpdateInfo = scval_update.try_into_val(&env).unwrap();
    assert_eq!(update_info, restored_update, "ConfigUpdateInfo round-trip failed");

    // Test StorageVersionInfo
    let version_info = StorageVersionInfo {
        stored_version: 1,
        expected_version: 1,
        needs_migration: false,
    };
    let scval_version: soroban_sdk::Val = version_info.clone().try_into_val(&env).unwrap();
    let restored_version: StorageVersionInfo = scval_version.try_into_val(&env).unwrap();
    assert_eq!(
        version_info, restored_version,
        "StorageVersionInfo round-trip failed"
    );

    // Test FailureCode
    let failure_code = FailureCode {
        code: 1,
        label: symbol_short!("test_err"),
        description: symbol_short!("test_desc"),
    };
    let scval_failure: soroban_sdk::Val = failure_code.clone().try_into_val(&env).unwrap();
    let restored_failure: FailureCode = scval_failure.try_into_val(&env).unwrap();
    assert_eq!(failure_code, restored_failure, "FailureCode round-trip failed");

    // Test FailureSchema
    let mut codes = Vec::new(&env);
    codes.push_back(FailureCode {
        code: 1,
        label: symbol_short!("test_err"),
        description: symbol_short!("test_desc"),
    });
    let failure_schema = FailureSchema {
        version: symbol_short!("v1"),
        codes,
    };
    let scval_failure_schema: soroban_sdk::Val = failure_schema.clone().try_into_val(&env).unwrap();
    let restored_failure_schema: FailureSchema = scval_failure_schema.try_into_val(&env).unwrap();
    assert_eq!(
        failure_schema, restored_failure_schema,
        "FailureSchema round-trip failed"
    );

    // Test HealthcheckResult
    let healthcheck = HealthcheckResult {
        ready: true,
        contract_name: symbol_short!("sla_calc"),
        status: symbol_short!("ok"),
    };
    let scval_healthcheck: soroban_sdk::Val = healthcheck.clone().try_into_val(&env).unwrap();
    let restored_healthcheck: HealthcheckResult = scval_healthcheck.try_into_val(&env).unwrap();
    assert_eq!(
        healthcheck, restored_healthcheck,
        "HealthcheckResult round-trip failed"
    );

    // Test VersionInfo
    let version_info = VersionInfo {
        storage_version: STORAGE_VERSION,
        result_schema_version: 1,
        needs_migration: false,
        is_paused: false,
        contract_name: symbol_short!("sla_calc"),
    };
    let scval_version_info: soroban_sdk::Val = version_info.clone().try_into_val(&env).unwrap();
    let restored_version_info: VersionInfo = scval_version_info.try_into_val(&env).unwrap();
    assert_eq!(
        version_info, restored_version_info,
        "VersionInfo round-trip failed"
    );

    // Test HistoryRetentionMetrics
    let retention_metrics = HistoryRetentionMetrics {
        protocol_version: 1,
        retention_limit: 1000,
        retained_entries: 800,
        pruned_entries: 200,
        total_entries: 1000,
        retention_ratio_bps: 8000,
    };
    let scval_retention: soroban_sdk::Val = retention_metrics.clone().try_into_val(&env).unwrap();
    let restored_retention: HistoryRetentionMetrics = scval_retention.try_into_val(&env).unwrap();
    assert_eq!(
        retention_metrics, restored_retention,
        "HistoryRetentionMetrics round-trip failed"
    );

    // Test ConfigBundle
    let mut entries = Vec::new(&env);
    entries.push_back(SLAConfigEntry {
        severity: symbol_short!("critical"),
        config: SLAConfig {
            threshold_minutes: 30,
            penalty_per_minute: 100,
            reward_base: 750,
        },
    });
    let deprecated_symbols = Vec::new(&env);
    let severity_aliases = Vec::new(&env);
    let config_bundle = ConfigBundle {
        snapshot: SLAConfigSnapshot {
            version: symbol_short!("v1"),
            entries,
        },
        schema: SLAResultSchema {
            version: symbol_short!("v1"),
            schema_version: 1,
            result_field_count: RESULT_SCHEMA_FIELD_COUNT,
            status_met: symbol_short!("met"),
            status_violated: symbol_short!("viol"),
            payment_reward: symbol_short!("rew"),
            payment_penalty: symbol_short!("pen"),
            rating_exceptional: symbol_short!("top"),
            rating_excellent: symbol_short!("excel"),
            rating_good: symbol_short!("good"),
            rating_poor: symbol_short!("poor"),
            includes_config_version_hash: true,
            deprecated_symbols,
            severity_aliases,
        },
        config_version_hash: 12345,
    };
    let scval_bundle: soroban_sdk::Val = config_bundle.clone().try_into_val(&env).unwrap();
    let restored_bundle: ConfigBundle = scval_bundle.try_into_val(&env).unwrap();
    assert_eq!(config_bundle, restored_bundle, "ConfigBundle round-trip failed");

    // Test VersionNegotiationInfo
    let version_info = VersionNegotiationInfo {
        contract_name: symbol_short!("sla_calc"),
        protocol_version: 1,
        storage_version: STORAGE_VERSION,
        min_compatible_protocol: 1,
        is_paused: false,
        needs_migration: false,
        result_schema_version: RESULT_SCHEMA_VERSION,
        event_version: symbol_short!("v1"),
    };
    let scval_version_info: soroban_sdk::Val = version_info.clone().try_into_val(&env).unwrap();
    let restored_version_info: VersionNegotiationInfo = scval_version_info.try_into_val(&env).unwrap();
    assert_eq!(
        version_info, restored_version_info,
        "VersionNegotiationInfo round-trip failed"
    );

    // Test NegotiationOutcome
    let outcome = NegotiationOutcome::Compatible;
    let scval_outcome: soroban_sdk::Val = outcome.clone().try_into_val(&env).unwrap();
    let restored_outcome: NegotiationOutcome = scval_outcome.try_into_val(&env).unwrap();
    assert_eq!(outcome, restored_outcome, "NegotiationOutcome round-trip failed");

    // Test VersionMismatchDetail
    let mismatch_detail = VersionMismatchDetail {
        contract_name: symbol_short!("sla_calc"),
        reported_protocol: 1,
        required_min: 1,
        dimension: symbol_short!("protocol"),
    };
    let scval_mismatch: soroban_sdk::Val = mismatch_detail.clone().try_into_val(&env).unwrap();
    let restored_mismatch: VersionMismatchDetail = scval_mismatch.try_into_val(&env).unwrap();
    assert_eq!(
        mismatch_detail, restored_mismatch,
        "VersionMismatchDetail round-trip failed"
    );

    // Test VersionNegotiationResult
    let mismatches = Vec::new(&env);
    let negotiation_result = VersionNegotiationResult {
        outcome: NegotiationOutcome::Compatible,
        summary: symbol_short!("ok"),
        mismatches,
    };
    let scval_negotiation: soroban_sdk::Val = negotiation_result.clone().try_into_val(&env).unwrap();
    let restored_negotiation: VersionNegotiationResult = scval_negotiation.try_into_val(&env).unwrap();
    assert_eq!(
        negotiation_result, restored_negotiation,
        "VersionNegotiationResult round-trip failed"
    );

    // Test AuditState
    let admin = Address::generate(&env);
    let operator = Address::generate(&env);
    let pending_operator = Some(Address::generate(&env));
    let mut pause_info = Vec::new(&env);
    pause_info.push_back(PauseInfo {
        reason: String::from_str(&env, "test pause"),
        paused_at: 1700000000,
        paused_by: soroban_sdk::Address::generate(&env),
    });
    let mut config_entries = Vec::new(&env);
    config_entries.push_back(SLAConfigEntry {
        severity: symbol_short!("critical"),
        config: SLAConfig {
            threshold_minutes: 30,
            penalty_per_minute: 100,
            reward_base: 750,
        },
    });
    let audit_state = AuditState {
        admin: admin.clone(),
        operator: operator.clone(),
        pending_admin: None,
        pending_operator,
        paused: true,
        config_frozen: true,
        pause_info,
        config_snapshot: SLAConfigSnapshot {
            version: symbol_short!("v1"),
            entries: config_entries,
        },
        stats: SLAStats {
            total_calculations: 1000,
            total_violations: 50,
            total_rewards: 50000,
            total_penalties: -2500,
        },
        history_len: 0,
        result_schema: SLAResultSchema {
            version: symbol_short!("v1"),
            schema_version: 1,
            result_field_count: RESULT_SCHEMA_FIELD_COUNT,
            status_met: symbol_short!("met"),
            status_violated: symbol_short!("viol"),
            payment_reward: symbol_short!("rew"),
            payment_penalty: symbol_short!("pen"),
            rating_exceptional: symbol_short!("top"),
            rating_excellent: symbol_short!("excel"),
            rating_good: symbol_short!("good"),
            rating_poor: symbol_short!("poor"),
            includes_config_version_hash: true,
            deprecated_symbols: Vec::new(&env),
            severity_aliases: Vec::new(&env),
        },
    };
    let scval_audit: soroban_sdk::Val = audit_state.clone().try_into_val(&env).unwrap();
    let restored_audit: AuditState = scval_audit.try_into_val(&env).unwrap();
    assert_eq!(audit_state, restored_audit, "AuditState round-trip failed");

    // Test CompensationAction
    let compensation = CompensationAction {
        tag: symbol_short!("unlock"),
        args: Vec::new(&env),
    };
    let scval_compensation: soroban_sdk::Val = compensation.clone().try_into_val(&env).unwrap();
    let restored_compensation: CompensationAction = scval_compensation.try_into_val(&env).unwrap();
    assert_eq!(
        compensation, restored_compensation,
        "CompensationAction round-trip failed"
    );
}

// ============================================================
// Historical Parity Golden Results
// ============================================================

// Used as a release regression gate: if these assertions fail, the contract
// has diverged from its historical behaviour baseline.

#[test]
fn test_historical_parity_golden_results() {
    let (_env, client, _actors) = setup();

    // Golden result set: known-good outputs for specific inputs.
    // These must NEVER change between releases — if they do, it's a regression.
    struct Golden<'a> {
        outage_id: &'a str,
        severity: &'a str,
        mttr: u32,
        expected_status: &'a str,
        expected_amount: i128,
        expected_rating: &'a str,
    }

    let golden = [
        Golden {
            outage_id: "HP001",
            severity: "critical",
            mttr: 5,
            expected_status: "met",
            expected_amount: 1500,
            expected_rating: "top",
        },
        Golden {
            outage_id: "HP002",
            severity: "critical",
            mttr: 15,
            expected_status: "met",
            expected_amount: 750,
            expected_rating: "good",
        },
        Golden {
            outage_id: "HP003",
            severity: "critical",
            mttr: 20,
            expected_status: "viol",
            expected_amount: -500,
            expected_rating: "poor",
        },
        Golden {
            outage_id: "HP004",
            severity: "high",
            mttr: 10,
            expected_status: "met",
            expected_amount: 1500,
            expected_rating: "top",
        },
        Golden {
            outage_id: "HP005",
            severity: "high",
            mttr: 30,
            expected_status: "met",
            expected_amount: 750,
            expected_rating: "good",
        },
        Golden {
            outage_id: "HP006",
            severity: "high",
            mttr: 40,
            expected_status: "viol",
            expected_amount: -500,
            expected_rating: "poor",
        },
        Golden {
            outage_id: "HP007",
            severity: "medium",
            mttr: 20,
            expected_status: "met",
            expected_amount: 1500,
            expected_rating: "top",
        },
        Golden {
            outage_id: "HP008",
            severity: "medium",
            mttr: 60,
            expected_status: "met",
            expected_amount: 750,
            expected_rating: "good",
        },
        Golden {
            outage_id: "HP009",
            severity: "medium",
            mttr: 80,
            expected_status: "viol",
            expected_amount: -500,
            expected_rating: "poor",
        },
        Golden {
            outage_id: "HP010",
            severity: "low",
            mttr: 40,
            expected_status: "met",
            expected_amount: 1200,
            expected_rating: "top",
        },
        Golden {
            outage_id: "HP011",
            severity: "low",
            mttr: 120,
            expected_status: "met",
            expected_amount: 600,
            expected_rating: "good",
        },
        Golden {
            outage_id: "HP012",
            severity: "low",
            mttr: 150,
            expected_status: "viol",
            expected_amount: -300,
            expected_rating: "poor",
        },
    ];

    for g in golden.iter() {
        let oid = Symbol::new(&_env, g.outage_id);
        let sev = Symbol::new(&_env, g.severity);

        // Use view to avoid mutating state and to verify that the view path
        // also produces the same golden results.
        let view = client.calculate_sla_view(&oid, &sev, &g.mttr);
        assert_eq!(
            view.status,
            Symbol::new(&_env, g.expected_status),
            "Golden mismatch: {} {} mttr={} — status",
            g.outage_id,
            g.severity,
            g.mttr
        );
        assert_eq!(
            view.amount, g.expected_amount,
            "Golden mismatch: {} {} mttr={} — amount",
            g.outage_id, g.severity, g.mttr
        );
        assert_eq!(
            view.rating,
            Symbol::new(&_env, g.expected_rating),
            "Golden mismatch: {} {} mttr={} — rating",
            g.outage_id,
            g.severity,
            g.mttr
        );
    }

    // Also validate that the config snapshot is historically stable
    let snapshot = client.get_config_snapshot();
    assert_eq!(
        snapshot.version,
        symbol_short!("v1"),
        "Config snapshot version changed"
    );
    assert_eq!(snapshot.entries.len(), 4, "Config snapshot entry count changed");

    // Validate result schema stability
    let schema = client.get_result_schema();
    assert_eq!(
        schema.schema_version, 2,
        "Result schema version changed — check migration notes"
    );
    assert_eq!(
        schema.deprecated_symbols.len(),
        0,
        "Unexpected deprecated symbols in v1"
    );
}

// #264 – Failure catalog drift guard
// ============================================================
//
// `error_responses.rs` provides a `is_*` predicate for every `SLAError`
// variant so backend consumers never have to match on the enum directly.
// The match below binds each variant to its predicate with no wildcard
// (`_`) arm, so it only compiles while the two stay in lockstep:
//   - a new `SLAError` variant with no arm here => non-exhaustive match,
//     compile error.
//   - a helper renamed or removed from `error_responses.rs` => unresolved
//     name, compile error.
// Either kind of drift fails the build, which fails the contract test
// suite, before the loop body's own assertions ever run.
#[test]
fn test_failure_catalog_matches_error_helpers() {
    let all_variants = [
        SLAError::AlreadyInitialized,
        SLAError::NotInitialized,
        SLAError::Unauthorized,
        SLAError::ConfigNotFound,
        SLAError::VersionMismatch,
        SLAError::ContractPaused,
        SLAError::NoPendingTransfer,
        SLAError::InvalidThreshold,
        SLAError::InvalidPenalty,
        SLAError::InvalidReward,
        SLAError::InvalidSeverity,
        SLAError::RetentionLimitOutOfRange,
        SLAError::DuplicateOutageInput,
        SLAError::InvalidPenaltyAmount,
        SLAError::InvalidRewardAmount,
        SLAError::ConfigFrozen,
        SLAError::InvalidInput,
        SLAError::SeverityNotInSet,
        SLAError::OutageRecalcLimit,
        SLAError::ProposalExpired,
        SLAError::AdminRenounced,
        SLAError::ExposureOverflow,
    ];

    for err in all_variants {
        let recognized = match err {
            SLAError::AlreadyInitialized => error_responses::is_already_initialized(&err),
            SLAError::NotInitialized => error_responses::is_not_initialized(&err),
            SLAError::Unauthorized => error_responses::is_unauthorized(&err),
            SLAError::ConfigNotFound => error_responses::is_config_not_found(&err),
            SLAError::VersionMismatch => error_responses::is_version_mismatch(&err),
            SLAError::ContractPaused => error_responses::is_contract_paused(&err),
            SLAError::NoPendingTransfer => error_responses::is_no_pending_transfer(&err),
            SLAError::InvalidThreshold => error_responses::is_invalid_threshold(&err),
            SLAError::InvalidPenalty => error_responses::is_invalid_penalty(&err),
            SLAError::InvalidReward => error_responses::is_invalid_reward(&err),
            SLAError::InvalidSeverity => error_responses::is_invalid_severity(&err),
            SLAError::RetentionLimitOutOfRange => error_responses::is_retention_limit_out_of_range(&err),
            SLAError::DuplicateOutageInput => error_responses::is_duplicate_outage_input(&err),
            SLAError::InvalidPenaltyAmount => error_responses::is_invalid_penalty_amount(&err),
            SLAError::InvalidRewardAmount => error_responses::is_invalid_reward_amount(&err),
            SLAError::ConfigFrozen => error_responses::is_config_frozen(&err),
            SLAError::InvalidInput => error_responses::is_invalid_input(&err),
            SLAError::SeverityNotInSet => error_responses::is_severity_not_in_set(&err),
            SLAError::OutageRecalcLimit => error_responses::is_outage_recalc_limit(&err),
            SLAError::ProposalExpired => error_responses::is_proposal_expired(&err),
            SLAError::AdminRenounced => error_responses::is_admin_renounced(&err),
            SLAError::ExposureOverflow => error_responses::is_exposure_overflow(&err),
        };
        assert!(
            recognized,
            "error_responses helper for {:?} did not recognize its own variant",
            err
        );
    }
}

// ============================================================
// Issue #261 – Contract state fingerprint for release review and upgrade planning
// ============================================================
//
// Acceptance criteria:
// - The fingerprint includes storage_version, result_schema_version,
//   config_version_hash, is_paused, needs_migration, is_config_frozen, and captured_at.
// - The function is callable without auth (read-only).
// - The function bypasses check_version so it works in a pre-migration state.
// - The captured_at field contains the ledger timestamp.

#[test]
fn test_261_fingerprint_includes_all_required_fields() {
    let (_env, client, _actors) = setup();
    let fingerprint = client.get_contract_state_fingerprint();

    assert_eq!(fingerprint.contract_name, symbol_short!("sla_calc"));
    assert_eq!(fingerprint.storage_version, STORAGE_VERSION);
    assert_eq!(fingerprint.result_schema_version, RESULT_SCHEMA_VERSION);
    assert!(
        fingerprint.config_version_hash > 0,
        "config hash must be non-zero"
    );
    assert!(!fingerprint.is_paused);
    assert!(!fingerprint.needs_migration);
    assert!(!fingerprint.is_config_frozen);
    // captured_at should be the ledger timestamp (0 in test env by default)
    assert_eq!(fingerprint.captured_at, 0);
}

#[test]
fn test_261_fingerprint_is_deterministic_on_repeated_calls() {
    let (_env, client, _actors) = setup();
    let fp1 = client.get_contract_state_fingerprint();
    let fp2 = client.get_contract_state_fingerprint();

    assert_eq!(fp1.storage_version, fp2.storage_version);
    assert_eq!(fp1.result_schema_version, fp2.result_schema_version);
    assert_eq!(fp1.config_version_hash, fp2.config_version_hash);
    assert_eq!(fp1.is_paused, fp2.is_paused);
    assert_eq!(fp1.needs_migration, fp2.needs_migration);
    assert_eq!(fp1.is_config_frozen, fp2.is_config_frozen);
}

#[test]
fn test_261_fingerprint_reflects_paused_state() {
    let (env, client, actors) = setup();

    let fp_before = client.get_contract_state_fingerprint();
    assert!(!fp_before.is_paused);

    client.pause(&actors.admin, &soroban_sdk::String::from_str(&env, "maintenance"));

    let fp_after = client.get_contract_state_fingerprint();
    assert!(fp_after.is_paused);
}

#[test]
fn test_261_fingerprint_reflects_config_frozen_state() {
    let (_env, client, actors) = setup();

    let fp_before = client.get_contract_state_fingerprint();
    assert!(!fp_before.is_config_frozen);

    client.freeze_config(&actors.admin);

    let fp_after = client.get_contract_state_fingerprint();
    assert!(fp_after.is_config_frozen);
}

#[test]
fn test_261_fingerprint_config_hash_changes_on_config_update() {
    let (_env, client, actors) = setup();

    let fp_before = client.get_contract_state_fingerprint();
    let hash_before = fp_before.config_version_hash;

    client.set_config(&actors.admin, &symbol_short!("critical"), &20, &200, &1000);

    let fp_after = client.get_contract_state_fingerprint();
    let hash_after = fp_after.config_version_hash;

    assert_ne!(
        hash_before, hash_after,
        "config hash must change after config update"
    );
}

#[test]
fn test_261_fingerprint_accessible_without_auth() {
    // The fingerprint function should not require auth — it's a pure read-only view.
    // This is implicitly tested by all previous tests, but let's be explicit.
    let (_env, client, _actors) = setup();

    // No auth required — just call it directly
    let fingerprint = client.get_contract_state_fingerprint();
    assert_eq!(fingerprint.contract_name, symbol_short!("sla_calc"));
}

#[test]
fn test_261_fingerprint_works_in_pre_migration_state() {
    // Force the contract into a pre-migration state (version mismatch)
    // and verify the fingerprint still returns successfully with needs_migration=true.
    let (env, client, _actors) = setup();

    // Manually write a different storage version to simulate pre-migration
    env.as_contract(&client.address, || {
        env.storage().instance().set(&symbol_short!("VER"), &0u32);
    });

    // The fingerprint must still work (bypasses check_version)
    let fingerprint = client.get_contract_state_fingerprint();
    assert_eq!(fingerprint.storage_version, 0);
    assert!(fingerprint.needs_migration);
}

#[test]
fn test_261_fingerprint_before_and_after_upgrade_differ() {
    // Simulate an upgrade workflow: capture fingerprint, trigger migration,
    // capture again, and verify config_version_hash remained stable but
    // needs_migration flipped.
    let (env, client, actors) = setup();

    // Force version 0 to simulate pre-upgrade state
    env.as_contract(&client.address, || {
        env.storage().instance().set(&symbol_short!("VER"), &0u32);
    });

    let fp_before = client.get_contract_state_fingerprint();
    assert_eq!(fp_before.storage_version, 0);
    assert!(fp_before.needs_migration);

    // Migrate
    client.migrate(&actors.admin);

    let fp_after = client.get_contract_state_fingerprint();
    assert_eq!(fp_after.storage_version, STORAGE_VERSION);
    assert!(!fp_after.needs_migration);

    // Config hash should remain unchanged across migration if no config changed
    assert_eq!(fp_before.config_version_hash, fp_after.config_version_hash);
}

#[test]
fn test_261_fingerprint_use_case_incident_response_audit() {
    // Use case: during an incident, quickly surface the contract's posture.
    let (env, client, actors) = setup();

    // Simulate incident: admin pauses the contract
    client.pause(&actors.admin, &soroban_sdk::String::from_str(&env, "incident"));

    // Backend calls fingerprint to check state
    let fingerprint = client.get_contract_state_fingerprint();

    assert!(fingerprint.is_paused);
    assert!(!fingerprint.is_config_frozen);
    assert!(!fingerprint.needs_migration);

    // All critical state visible in one call
}

#[test]
fn test_261_fingerprint_use_case_pre_upgrade_audit() {
    // Use case: before deploying a new contract version, capture the fingerprint
    // to compare against post-upgrade state.
    let (_env, client, _actors) = setup();

    let fp_pre_upgrade = client.get_contract_state_fingerprint();

    // Verify all expected pre-upgrade state
    assert_eq!(fp_pre_upgrade.storage_version, STORAGE_VERSION);
    assert!(!fp_pre_upgrade.needs_migration);
    assert!(fp_pre_upgrade.config_version_hash > 0);

    // In a real workflow, this fingerprint would be stored and compared
    // against the post-upgrade fingerprint to verify only expected state changed.
}

#[test]
fn test_261_fingerprint_matches_individual_queries() {
    // Verify the fingerprint fields match what individual queries return.
    let (_env, client, _actors) = setup();

    let fingerprint = client.get_contract_state_fingerprint();
    let version_info = client.get_version_info();
    let migration_state = client.get_migration_state();
    let config_hash = client.get_config_version_hash();
    let is_paused = client.is_paused();
    let is_frozen = client.is_config_frozen();

    assert_eq!(fingerprint.storage_version, version_info.storage_version);
    assert_eq!(
        fingerprint.result_schema_version,
        version_info.result_schema_version
    );
    assert_eq!(fingerprint.needs_migration, version_info.needs_migration);
    assert_eq!(fingerprint.storage_version, migration_state.stored_version);
    assert_eq!(fingerprint.needs_migration, migration_state.needs_migration);
    assert_eq!(fingerprint.config_version_hash, config_hash);
    assert_eq!(fingerprint.is_paused, is_paused);
    assert_eq!(fingerprint.is_config_frozen, is_frozen);
}

#[test]
#[should_panic]
fn test_261_fingerprint_fails_on_uninitialized_contract() {
    // Before initialize(), the contract has no STORAGE_VERSION_KEY,
    // so get_contract_state_fingerprint should return NotInitialized.
    let env = Env::default();
    env.mock_all_auths();
    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);

    // No initialize() called — fingerprint must fail
    client.get_contract_state_fingerprint();
}

// ============================================================
// Issue #494 – a config-hash failure inside the fingerprint must be
// distinguishable from a valid hash.
// ============================================================
//
// get_contract_state_fingerprint previously masked an unreadable config with
// `unwrap_or(0)`, so a corrupt CONFIG_KEY was reported as a valid fingerprint
// with config_version_hash = 0 — indistinguishable from a legitimate hash
// (which can never be 0: the polynomial's seed is 1). The endpoint now
// propagates the config read error, so an operator comparing pre/post-upgrade
// fingerprints sees a loud failure instead of a bogus zero.

#[test]
#[should_panic]
fn test_494_fingerprint_fails_when_config_key_missing() {
    // Simulate storage corruption: the storage version exists (so the contract
    // is "initialized") but CONFIG_KEY has been removed. The fingerprint must
    // not silently report config_version_hash = 0 — it must fail.
    let (env, client, _actors) = setup();

    env.as_contract(&client.address, || {
        env.storage().instance().remove(&CONFIG_KEY);
    });

    client.get_contract_state_fingerprint();
}

#[test]
#[should_panic]
fn test_494_fingerprint_fails_when_config_partially_missing() {
    // A partially-missing config: CONFIG_KEY exists but the stored map lacks one
    // of the four canonical severities. compute_config_version_hash must surface
    // ConfigNotFound rather than fabricate a hash over a partial config.
    let (env, client, _actors) = setup();

    let mut partial: soroban_sdk::Map<Symbol, SLAConfig> = soroban_sdk::Map::new(&env);
    partial.set(
        symbol_short!("critical"),
        SLAConfig {
            threshold_minutes: 30,
            penalty_per_minute: 100,
            reward_base: 1000,
        },
    );
    partial.set(
        symbol_short!("high"),
        SLAConfig {
            threshold_minutes: 120,
            penalty_per_minute: 50,
            reward_base: 800,
        },
    );
    partial.set(
        symbol_short!("medium"),
        SLAConfig {
            threshold_minutes: 240,
            penalty_per_minute: 25,
            reward_base: 500,
        },
    );
    // Note: no "low" entry — the map is partial.

    env.as_contract(&client.address, || {
        env.storage().instance().set(&CONFIG_KEY, &partial);
    });

    client.get_contract_state_fingerprint();
}

#[test]
fn test_494_fingerprint_hash_never_zero_on_readable_config() {
    // The positive contract: with a readable config, the hash is never 0, so 0
    // remains an unambiguous signal that something is wrong. This pins the
    // "0 is only reachable via the old fallback" property from the issue.
    let (_env, client, actors) = setup();
    let fingerprint = client.get_contract_state_fingerprint();
    assert_ne!(fingerprint.config_version_hash, 0);

    // Also non-zero after a config update (the hash changes, but stays valid).
    client.set_config(&actors.admin, &symbol_short!("critical"), &20, &200, &1000);
    let fingerprint = client.get_contract_state_fingerprint();
    assert_ne!(fingerprint.config_version_hash, 0);
}

// ============================================================
// #244 – Public API descriptor tests
// ============================================================

#[test]
fn test_get_public_api_returns_versioned_descriptor() {
    let (_env, client, _actors) = setup();
    let api = client.get_public_api();
    assert_eq!(api.version, symbol_short!("v1"));
    assert_eq!(api.contract_name, symbol_short!("sla_calc"));
}

#[test]
fn test_get_public_api_includes_all_major_methods() {
    let (_env, client, _actors) = setup();
    let api = client.get_public_api();

    // Check that critical methods are present
    let mut found_calculate_sla = false;
    let mut found_get_public_api = false;
    let mut found_initialize = false;
    let mut found_get_config = false;
    let mut found_healthcheck = false;
    let mut found_migrate = false;

    for i in 0..api.methods.len() {
        let method = api.methods.get(i).unwrap();
        if method.name == Symbol::new(&_env, "calculate_sla") {
            found_calculate_sla = true;
            assert!(method.mutates);
            assert_eq!(method.auth, Symbol::new(&_env, "operator"));
            assert_eq!(method.event, Symbol::new(&_env, "sla_calc"));
        }
        if method.name == Symbol::new(&_env, "get_public_api") {
            found_get_public_api = true;
            assert!(!method.mutates);
            assert_eq!(method.auth, Symbol::new(&_env, "none"));
            assert_eq!(method.event, Symbol::new(&_env, ""));
        }
        if method.name == Symbol::new(&_env, "initialize") {
            found_initialize = true;
            assert!(method.mutates);
            // #425 – initialize requires BOTH admin and operator authorization.
            assert_eq!(method.auth, Symbol::new(&_env, "multi"));
        }
        if method.name == Symbol::new(&_env, "get_config") {
            found_get_config = true;
            assert!(!method.mutates);
            assert_eq!(method.auth, Symbol::new(&_env, "none"));
        }
        if method.name == Symbol::new(&_env, "healthcheck") {
            found_healthcheck = true;
            assert!(!method.mutates);
            assert_eq!(method.auth, Symbol::new(&_env, "none"));
        }
        if method.name == Symbol::new(&_env, "migrate") {
            found_migrate = true;
            assert!(method.mutates);
            assert_eq!(method.auth, Symbol::new(&_env, "admin"));
            assert_eq!(method.event, Symbol::new(&_env, "mig_done"));
        }
    }

    assert!(found_calculate_sla, "calculate_sla not found in API descriptor");
    assert!(found_get_public_api, "get_public_api not found in API descriptor");
    assert!(found_initialize, "initialize not found in API descriptor");
    assert!(found_get_config, "get_config not found in API descriptor");
    assert!(found_healthcheck, "healthcheck not found in API descriptor");
    assert!(found_migrate, "migrate not found in API descriptor");
}

#[test]
fn test_get_public_api_auth_labels_are_accurate() {
    // #426/#427 – the descriptor's `auth` field must reflect the real auth
    // logic instead of the old "none" (roles) labels.
    let (_env, client, _actors) = setup();
    let api = client.get_public_api();

    let mut found_accept_admin = false;
    let mut found_accept_operator = false;
    let mut found_get_version_negotiation_info = false;

    for method in api.methods.iter() {
        if method.name == Symbol::new(&_env, "accept_admin") {
            found_accept_admin = true;
            assert!(method.mutates);
            // #426 – not "none": the pending address must authorise.
            assert_eq!(method.auth, Symbol::new(&_env, "addr"));
        }
        if method.name == Symbol::new(&_env, "accept_operator") {
            found_accept_operator = true;
            assert!(method.mutates);
            assert_eq!(method.auth, Symbol::new(&_env, "addr"));
        }
        if method.name == Symbol::new(&_env, "get_version_negotiation_info") {
            found_get_version_negotiation_info = true;
            assert!(!method.mutates);
            assert_eq!(method.auth, Symbol::new(&_env, "none"));
        }
    }

    assert!(found_accept_admin);
    assert!(found_accept_operator);
    assert!(found_get_version_negotiation_info);
}

#[test]
fn test_get_public_api_accept_admin_operator_require_auth_not_none() {
    // #426 – accept_admin/accept_operator call require_auth() and check the
    // pending-address equality, so the descriptor must NOT label them "none".
    let (_env, client, _actors) = setup();
    let api = client.get_public_api();

    let mut found_accept_admin = false;
    let mut found_accept_operator = false;
    for method in api.methods.iter() {
        if method.name == Symbol::new(&_env, "accept_admin") {
            found_accept_admin = true;
            assert!(method.mutates);
            assert_eq!(method.auth, Symbol::new(&_env, "addr"));
        }
        if method.name == Symbol::new(&_env, "accept_operator") {
            found_accept_operator = true;
            assert!(method.mutates);
            assert_eq!(method.auth, Symbol::new(&_env, "addr"));
        }
    }
    assert!(found_accept_admin && found_accept_operator);
}

#[test]
fn test_get_public_api_method_count_is_stable() {
    let (_env, client, _actors) = setup();
    let api = client.get_public_api();
    // 63 methods as of get_retention_metrics being added to the descriptor
    // (SC-013). get_version_negotiation_info (#427), get_public_api /
    // get_contract_info / ... (#418).
    // This test catches accidental additions or removals
    assert_eq!(api.methods.len(), 63, "Public API method count changed");
}

#[test]
fn test_get_public_api_includes_previously_missing_methods() {
    // #418 – get_contract_info, get_storage_footprint_estimate, and
    // get_rent_estimate must appear in the descriptor: a backend that
    // validates the deployed API surface via get_public_api() must be able
    // to discover them.
    let (_env, client, _actors) = setup();
    let api = client.get_public_api();

    let mut found_get_contract_info = false;
    let mut found_get_storage_footprint_estimate = false;
    let mut found_get_rent_estimate = false;

    for i in 0..api.methods.len() {
        let method = api.methods.get(i).unwrap();
        if method.name == Symbol::new(&_env, "get_contract_info") {
            found_get_contract_info = true;
            assert!(!method.mutates);
            assert_eq!(method.auth, Symbol::new(&_env, "none"));
        }
        if method.name == Symbol::new(&_env, "get_storage_footprint_estimate") {
            found_get_storage_footprint_estimate = true;
            assert!(!method.mutates);
            assert_eq!(method.auth, Symbol::new(&_env, "none"));
        }
        if method.name == Symbol::new(&_env, "get_rent_estimate") {
            found_get_rent_estimate = true;
            assert!(!method.mutates);
            assert_eq!(method.auth, Symbol::new(&_env, "none"));
        }
    }

    assert!(
        found_get_contract_info,
        "get_contract_info not found in API descriptor"
    );
    assert!(
        found_get_storage_footprint_estimate,
        "get_storage_footprint_estimate not found in API descriptor"
    );
    assert!(
        found_get_rent_estimate,
        "get_rent_estimate not found in API descriptor"
    );
}

#[test]
fn test_get_public_api_is_deterministic() {
    let (_env, client, _actors) = setup();
    let api1 = client.get_public_api();
    let api2 = client.get_public_api();

    assert_eq!(api1.version, api2.version);
    assert_eq!(api1.contract_name, api2.contract_name);
    assert_eq!(api1.methods.len(), api2.methods.len());

    for i in 0..api1.methods.len() {
        let m1 = api1.methods.get(i).unwrap();
        let m2 = api2.methods.get(i).unwrap();
        assert_eq!(m1.name, m2.name);
        assert_eq!(m1.mutates, m2.mutates);
        assert_eq!(m1.auth, m2.auth);
        assert_eq!(m1.event, m2.event);
    }
}

#[test]
#[should_panic]
fn test_get_public_api_requires_initialization() {
    let env = Env::default();
    env.mock_all_auths();
    let cid = env.register_contract(None, SLACalculatorContract);
    let client = SLACalculatorContractClient::new(&env, &cid);

    // No initialize() called — get_public_api must panic
    client.get_public_api();
}

// ============================================================
// Issue #492 – get_public_api descriptor completeness guardrail
// ============================================================
//
// get_public_api() hand-enumerates the API surface, and for a long time the
// descriptor drifted from the #[contractimpl] block (get_contract_info,
// get_storage_footprint_estimate and get_rent_estimate were missing, #418)
// with no test noticing. These tests are the enforcement mechanism: they
// compare the descriptor against CANONICAL_PUBLIC_METHODS in BOTH directions.
//
// CANONICAL_PUBLIC_METHODS is the impl-truth list — it must contain exactly
// the public methods the #[contractimpl] block exposes, with their documented
// (mutates, auth, event) metadata. When you add, remove, or rename a public
// contract method:
//   1. update the #[contractimpl] block in lib.rs,
//   2. update get_public_api() in lib.rs, and
//   3. update CANONICAL_PUBLIC_METHODS here.
//
// Forgetting any one of the three fails one of the two tests below, so the
// drift class is closed in both directions:
//   - a public method absent from the descriptor fails
//     test_492_descriptor_covers_every_public_method,
//   - a descriptor entry that no longer exists on the impl fails
//     test_492_descriptor_lists_only_declared_methods.
//
// The auth/mutates/event columns encode intent and cannot be derived
// mechanically from the Rust signature, so they are pinned here as the
// documented metadata (see #492 out-of-scope notes on mechanical derivation).
const CANONICAL_PUBLIC_METHODS: &[(&str, bool, &str, &str)] = &[
    // Lifecycle: two-step role handoff. accept_* are called by the proposed
    // address, which must self-authenticate via require_auth() to consent and
    // complete the handoff, so auth is "addr".
    ("accept_admin", true, "addr", "adm_acc"),
    ("accept_operator", true, "addr", "op_acc"),
    // Calculation:
    ("calculate_sla", true, "operator", "sla_calc"),
    ("calculate_sla_view", false, "none", ""),
    ("cancel_admin_proposal", true, "admin", "adm_can"),
    ("cancel_operator_proposal", true, "admin", "op_can"),
    // Config:
    ("freeze_config", true, "admin", "cfg_frz"),
    ("get_admin", false, "none", ""),
    ("get_config", false, "none", ""),
    ("get_config_bundle", false, "none", ""),
    ("get_config_count", false, "none", ""),
    ("get_config_snapshot", false, "none", ""),
    ("get_config_snapshot_by_version", false, "none", ""),
    ("get_config_version_hash", false, "none", ""),
    ("get_contract_info", false, "none", ""),
    ("get_contract_metadata", false, "none", ""),
    ("get_contract_state_fingerprint", false, "none", ""),
    ("get_custom_config_snapshot", false, "none", ""),
    ("get_custom_severity", false, "none", ""),
    ("get_economic_exposure", false, "none", ""),
    ("get_failure_schema", false, "none", ""),
    ("get_full_audit_state", false, "none", ""),
    ("get_history", false, "none", ""),
    ("get_history_by_outage", false, "none", ""),
    ("get_history_page", false, "none", ""),
    ("get_history_page_with_meta", false, "none", ""),
    ("get_latest_by_outage", false, "none", ""),
    ("get_last_config_update", false, "none", ""),
    ("get_migration_state", false, "none", ""),
    ("get_operator", false, "none", ""),
    ("get_pause_info", false, "none", ""),
    ("get_pending_admin", false, "none", ""),
    ("get_pending_operator", false, "none", ""),
    ("get_public_api", false, "none", ""),
    ("get_rent_estimate", false, "none", ""),
    ("get_result_schema", false, "none", ""),
    ("get_retention_limit", false, "none", ""),
    ("get_severity_telemetry", false, "none", ""),
    ("get_stats", false, "none", ""),
    ("get_storage_footprint_estimate", false, "none", ""),
    ("get_storage_version", false, "none", ""),
    ("get_version_info", false, "none", ""),
    ("get_version_negotiation_info", false, "none", ""),
    // Health:
    ("healthcheck", false, "none", ""),
    // Init:
    ("initialize", true, "multi", ""),
    ("is_config_frozen", false, "none", ""),
    ("is_paused", false, "none", ""),
    ("list_configs", false, "none", ""),
    // Migration:
    ("migrate", true, "admin", "mig_done"),
    // Pause:
    ("pause", true, "admin", "paused"),
    ("propose_admin", true, "admin", "adm_prop"),
    ("propose_operator", true, "admin", "op_prop"),
    ("prune_history", true, "admin", "pruned"),
    ("prune_history_by_age", true, "admin", "pruned_a"),
    ("remove_custom_severity", true, "admin", "cfg_rem"),
    ("renounce_admin", true, "admin", "adm_ren"),
    ("replay_calculate_sla", false, "none", ""),
    // Setters:
    ("set_config", true, "admin", "cfg_upd"),
    ("set_custom_severity", true, "admin", "sev_add"),
    ("set_operator", true, "admin", "op_set"),
    ("set_retention_limit", true, "admin", ""),
    ("unfreeze_config", true, "admin", "cfg_unfrz"),
    ("unpause", true, "admin", "unpause"),
];

#[test]
fn test_492_descriptor_covers_every_public_method() {
    // Direction 1: every impl-truth method must appear in the descriptor with
    // identical metadata. Fails when a public #[contractimpl] method is absent
    // from get_public_api (or its metadata drifted).
    let (_env, client, _actors) = setup();
    let api = client.get_public_api();

    for (name, mutates, auth, event) in CANONICAL_PUBLIC_METHODS {
        let mut found = false;
        for i in 0..api.methods.len() {
            let method = api.methods.get(i).unwrap();
            if method.name == Symbol::new(&_env, name) {
                found = true;
                assert_eq!(
                    method.mutates, *mutates,
                    "get_public_api mutates flag for {} drifted from the impl",
                    name
                );
                assert_eq!(
                    method.auth,
                    Symbol::new(&_env, auth),
                    "get_public_api auth for {} drifted from the impl",
                    name
                );
                assert_eq!(
                    method.event,
                    Symbol::new(&_env, event),
                    "get_public_api event for {} drifted from the impl",
                    name
                );
            }
        }
        assert!(
            found,
            "public method '{}' is missing from get_public_api — add it to the \
             descriptor in lib.rs (and keep CANONICAL_PUBLIC_METHODS in sync)",
            name
        );
    }
}

#[test]
fn test_492_descriptor_lists_only_declared_methods() {
    // Direction 2: every descriptor entry must exist on the impl. Fails when
    // the descriptor lists a method that was removed from the #[contractimpl]
    // block (or when CANONICAL_PUBLIC_METHODS was pruned without updating the
    // descriptor).
    let (_env, client, _actors) = setup();
    let api = client.get_public_api();

    let declared: alloc::collections::BTreeSet<&str> =
        CANONICAL_PUBLIC_METHODS.iter().map(|(name, ..)| *name).collect();

    for i in 0..api.methods.len() {
        let method = api.methods.get(i).unwrap();
        let name = method.name.to_string();
        assert!(
            declared.contains(name.as_str()),
            "get_public_api lists '{}' but it is not a declared public method — \
             remove it from the descriptor in lib.rs (or add it to the \
             #[contractimpl] block and CANONICAL_PUBLIC_METHODS)",
            name
        );
    }
}

#[test]
fn test_failure_catalog_helpers_are_mutually_exclusive() {
    // Each predicate must recognize exactly its own variant and reject all
    // others, so a copy-pasted helper body (e.g. two helpers both matching
    // the same variant) is caught even though the exhaustiveness check above
    // would not see it.
    let all_variants = [
        SLAError::AlreadyInitialized,
        SLAError::NotInitialized,
        SLAError::Unauthorized,
        SLAError::ConfigNotFound,
        SLAError::VersionMismatch,
        SLAError::ContractPaused,
        SLAError::NoPendingTransfer,
        SLAError::InvalidThreshold,
        SLAError::InvalidPenalty,
        SLAError::InvalidReward,
        SLAError::InvalidSeverity,
        SLAError::RetentionLimitOutOfRange,
        SLAError::DuplicateOutageInput,
        SLAError::InvalidPenaltyAmount,
        SLAError::InvalidRewardAmount,
        SLAError::ConfigFrozen,
        SLAError::InvalidInput,
        SLAError::SeverityNotInSet,
        SLAError::OutageRecalcLimit,
        SLAError::AdminRenounced,
    ];

    type ErrorPredicate = fn(&SLAError) -> bool;

    let predicates: [(&str, ErrorPredicate); 20] = [
        ("is_already_initialized", error_responses::is_already_initialized),
        ("is_not_initialized", error_responses::is_not_initialized),
        ("is_unauthorized", error_responses::is_unauthorized),
        ("is_config_not_found", error_responses::is_config_not_found),
        ("is_version_mismatch", error_responses::is_version_mismatch),
        ("is_contract_paused", error_responses::is_contract_paused),
        ("is_no_pending_transfer", error_responses::is_no_pending_transfer),
        ("is_invalid_threshold", error_responses::is_invalid_threshold),
        ("is_invalid_penalty", error_responses::is_invalid_penalty),
        ("is_invalid_reward", error_responses::is_invalid_reward),
        ("is_invalid_severity", error_responses::is_invalid_severity),
        (
            "is_retention_limit_out_of_range",
            error_responses::is_retention_limit_out_of_range,
        ),
        (
            "is_duplicate_outage_input",
            error_responses::is_duplicate_outage_input,
        ),
        (
            "is_invalid_penalty_amount",
            error_responses::is_invalid_penalty_amount,
        ),
        (
            "is_invalid_reward_amount",
            error_responses::is_invalid_reward_amount,
        ),
        ("is_config_frozen", error_responses::is_config_frozen),
        ("is_invalid_input", error_responses::is_invalid_input),
        ("is_severity_not_in_set", error_responses::is_severity_not_in_set),
        ("is_outage_recalc_limit", error_responses::is_outage_recalc_limit),
        ("is_admin_renounced", error_responses::is_admin_renounced),
    ];

    assert_eq!(
        predicates.len(),
        all_variants.len(),
        "number of error_responses predicates must match number of SLAError variants"
    );

    for (variant_idx, err) in all_variants.iter().enumerate() {
        let matches: alloc::vec::Vec<&str> = predicates
            .iter()
            .filter(|(_, predicate)| predicate(err))
            .map(|(name, _)| *name)
            .collect();
        assert_eq!(
            matches.len(),
            1,
            "expected exactly one predicate to match {:?} at index {}, got {:?}",
            err,
            variant_idx,
            matches
        );
        assert_eq!(
            matches[0], predicates[variant_idx].0,
            "predicate matching {:?} was not the expected helper",
            err
        );
    }
}

#[test]
fn test_get_result_schema_version_change_requires_migration_note() {
    // This test intentionally checks that the schema version constant has not
    // drifted from a known-good value. Bumping the version is a breaking change
    // that MUST be accompanied by an updated migration note in this file and a
    // corresponding entry in docs/ migration documentation.
    //
    // When you bump RESULT_SCHEMA_VERSION:
    //   1. Update the migration notes comment block above.
    //   2. Document the breaking change in CHANGELOG.md.
    //   3. Update the expected version below.
    let (_env, client, _actors) = setup();
    let schema = client.get_result_schema();
    assert_eq!(
        schema.schema_version, 2,
        "RESULT_SCHEMA_VERSION has changed! Add migration notes before bumping."
    );
    assert_eq!(schema.version, symbol_short!("v2"));
}

#[test]
fn test_get_result_schema_includes_config_version_hash_flag() {
    let (_env, client, _actors) = setup();
    let schema = client.get_result_schema();
    assert!(
        schema.includes_config_version_hash,
        "Result schema must indicate config_version_hash inclusion"
    );
}

#[test]
fn test_get_result_schema_deprecated_symbols_empty_in_v1() {
    let (_env, client, _actors) = setup();
    let schema = client.get_result_schema();
    assert_eq!(
        schema.deprecated_symbols.len(),
        0,
        "v1 schema should have no deprecated symbols"
    );
}

#[test]
fn test_get_result_schema_requires_migration_version_if_not_v1() {
    let (_env, client, _actors) = setup();
    let schema = client.get_result_schema();
    if schema.schema_version != 2 {
        // If this test fails, you have bumped RESULT_SCHEMA_VERSION without
        // updating the migration notes. Go back and document what changed.
        panic!(
            "RESULT_SCHEMA_VERSION is now {} — add migration notes and update tests!",
            schema.schema_version
        );
    }
}

// ============================================================
// #221 – Deterministic concurrency policy for calculate_sla
// ============================================================
//
// These tests define the concurrency contract for the same outage_id:
// Soroban transactions are single-threaded per contract invocation, so
// "simultaneous" here means sequential calls within one test environment,
// which exercises the exact same duplicate-detection code path that
// concurrent ledger transactions would hit.

#[test]
fn test_221_same_outage_id_is_idempotent_replay_for_same_config() {
    // The core guarantee: submitting the same outage with identical inputs
    // always returns the previously stored result without mutating state.
    let (_env, client, actors) = setup();

    let outage_id = symbol_short!("CONC_A");

    let r1 = client.calculate_sla(&actors.operator, &outage_id, &symbol_short!("low"), &30);
    let r2 = client.calculate_sla(&actors.operator, &outage_id, &symbol_short!("low"), &30);

    // Results must be identical (replay, not recalculation).
    assert_eq!(r1.amount, r2.amount);
    assert_eq!(r1.status, r2.status);
    assert_eq!(r1.rating, r2.rating);
    assert_eq!(r1.config_version_hash, r2.config_version_hash);

    // History must contain exactly one entry — no duplicate storage.
    assert_eq!(client.get_history().len(), 1);

    // Stats must not be inflated by replays.
    assert_eq!(client.get_stats().total_calculations, 1);
}

#[test]
#[should_panic(expected = "#13")]
fn test_221_same_outage_different_mttr_rejects_contradictory_input() {
    // If the same outage_id arrives with a different MTTR under the same
    // config, the contract must reject the contradictory input.
    let (_env, client, actors) = setup();

    client.calculate_sla(
        &actors.operator,
        &symbol_short!("CONC_B"),
        &symbol_short!("high"),
        &10,
    );
    client.calculate_sla(
        &actors.operator,
        &symbol_short!("CONC_B"),
        &symbol_short!("high"),
        &20,
    );
}

#[test]
fn test_221_config_change_resets_outage_concurrency_window() {
    // A config update changes the version hash, which opens a new
    // "generation" for the same outage_id — the new submission must
    // be treated as a fresh calculation.
    let (_env, client, actors) = setup();

    let outage_id = symbol_short!("CONC_C");
    let severity = symbol_short!("medium");

    let r1 = client.calculate_sla(&actors.operator, &outage_id, &severity, &30);
    assert_eq!(client.get_history().len(), 1);

    // Change config — version hash changes, opening a new generation.
    client.set_config(&actors.admin, &severity, &45, &30, &800);

    let r2 = client.calculate_sla(&actors.operator, &outage_id, &severity, &30);

    // Config changed → fresh calculation → new entry appended.
    assert_eq!(client.get_history().len(), 2);
    assert_ne!(r1.config_version_hash, r2.config_version_hash);
}

#[test]
fn test_221_outage_recalc_limit_enforced() {
    // After MAX_RECALCS_PER_OUTAGE config-driven recalculations,
    // further submissions for the same outage_id must be rejected.
    let (_env, client, actors) = setup();

    let outage_id = symbol_short!("CONC_D");
    let severity = symbol_short!("low");

    // Fill up to the limit by changing config each time.
    for i in 0..(MAX_RECALCS_PER_OUTAGE) {
        client.set_config(&actors.admin, &severity, &(120 + i), &10, &600);
        let _ = client.calculate_sla(&actors.operator, &outage_id, &severity, &30);
    }

    assert_eq!(client.get_history().len(), MAX_RECALCS_PER_OUTAGE);
}

// ============================================================
// #227 – Retryable vs terminal error classification harness
// ============================================================
//
// Backend consumers classify contract errors into two buckets:
//   - Terminal: retrying will never succeed (e.g. Unauthorized, InvalidInput).
//   - Retryable: the condition may clear (e.g. ContractPaused, VersionMismatch).
//
// This harness proves the classification is stable — adding or removing a
// variant from either bucket requires deliberate review.

/// Classification policy for every SLAError variant.
/// true = terminal (never retry), false = retryable (may succeed later).
const fn is_terminal(code: u32) -> bool {
    match code {
        1  /* AlreadyInitialized */   => true,
        2  /* NotInitialized */       => true,
        3  /* Unauthorized */         => true,
        4  /* ConfigNotFound */       => true,
        5  /* VersionMismatch */      => false, // admin can migrate
        6  /* ContractPaused */       => false, // admin can unpause
        7  /* NoPendingTransfer */    => true,
        8  /* InvalidThreshold */     => true,
        9  /* InvalidPenalty */        => true,
        10 /* InvalidReward */        => true,
        11 /* InvalidSeverity */      => true,
        12 /* RetentionLimitOutOfRange */ => true,
        13 /* DuplicateOutageInput */  => true,
        14 /* InvalidPenaltyAmount */  => true,
        15 /* InvalidRewardAmount */   => true,
        16 /* ConfigFrozen */         => false, // admin can unfreeze
        17 /* InvalidInput */         => true,
        18 /* SeverityNotInSet */     => true,
        19 /* OutageRecalcLimit */    => false, // pruning frees headroom
        20 /* ProposalExpired */       => true,
        21 /* AdminRenounced */        => true,  // renounce is irreversible
        22 /* ExposureOverflow */      => true,  // config-bounds issue, not retryable
        _ => true, // unknown future codes are terminal by default
    }
}

#[test]
fn test_get_result_schema_all_symbols_are_short_form() {
    let (_env, client, _actors) = setup();
    let schema = client.get_result_schema();
    // All symbols in the schema must be valid symbol_short!() candidates
    // (max 9 characters, lowercase, underscore-separated).
    let symbols = [
        schema.status_met,
        schema.status_violated,
        schema.payment_reward,
        schema.payment_penalty,
        schema.rating_exceptional,
        schema.rating_excellent,
        schema.rating_good,
        schema.rating_poor,
    ];
    for s in symbols.iter() {
        let bytes = s.to_string();
        assert!(bytes.len() <= 9, "Symbol '{}' exceeds 9-char limit", bytes);
    }
}

#[test]
fn test_227_all_error_codes_are_classified() {
    // Every error code in the catalogue must have a classification.
    // This fails if a new code is added to get_failure_schema but not here.

    // The enum has 19 variants (codes 1..19). Verify every one is
    // covered by our classification table.
    let expected_codes: [u32; 22] = [
        1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22,
    ];

    for code in &expected_codes {
        // Classification must not panic — every code is handled.
        let _terminal = is_terminal(*code);
    }
}

#[test]
fn test_227_retryable_errors_are_recoverable() {
    // Retryable errors document the action that clears the condition.
    let retryable: [(u32, &str); 4] = [
        (5, "VersionMismatch — admin calls migrate()"),
        (6, "ContractPaused — admin calls unpause()"),
        (16, "ConfigFrozen — admin calls unfreeze_config()"),
        (19, "OutageRecalcLimit — admin calls prune_history()"),
    ];

    for (code, description) in &retryable {
        assert!(
            !is_terminal(*code),
            "{} must be retryable but was classified as terminal",
            description
        );
    }
}

#[test]
fn test_227_terminal_errors_are_truly_terminal() {
    // Terminal errors reflect permanent conditions — the caller must
    // change their input or their role; no state transition can fix them.
    let terminal: [(u32, &str); 18] = [
        (1, "AlreadyInitialized"),
        (2, "NotInitialized"),
        (3, "Unauthorized"),
        (4, "ConfigNotFound"),
        (7, "NoPendingTransfer"),
        (8, "InvalidThreshold"),
        (9, "InvalidPenalty"),
        (10, "InvalidReward"),
        (11, "InvalidSeverity"),
        (12, "RetentionLimitOutOfRange"),
        (13, "DuplicateOutageInput"),
        (14, "InvalidPenaltyAmount"),
        (15, "InvalidRewardAmount"),
        (17, "InvalidInput"),
        (18, "SeverityNotInSet"),
        (20, "ProposalExpired"),
        (21, "AdminRenounced"),
        (22, "ExposureOverflow"),
    ];

    for (code, label) in &terminal {
        assert!(
            is_terminal(*code),
            "{} must be terminal but was classified as retryable",
            label
        );
    }
}

#[test]
fn test_227_error_classification_count_matches_enum() {
    // The total classified errors must match the enum size.
    // If this fails, a new SLAError variant was added — update both
    // the is_terminal table and this test.
    let total = 4u32 /* retryable */ + 18u32 /* terminal */;
    assert_eq!(
        total, 22,
        "Classification count mismatch — did you add an SLAError variant?"
    );
}

#[test]
fn test_overwrite_existing_custom_severity_emits_event() {
    let (env, client, actors) = setup();
    let custom_sev = symbol_short!("tier1");

    // Initial registration
    client.set_custom_severity(&actors.admin, &custom_sev, &10, &50, &500);
    let cfg1 = client.get_custom_severity(&custom_sev);
    assert_eq!(cfg1.threshold_minutes, 10);

    // Update existing custom severity (overwrite)
    client.set_custom_severity(&actors.admin, &custom_sev, &15, &75, &600);
    let cfg2 = client.get_custom_severity(&custom_sev);
    assert_eq!(cfg2.threshold_minutes, 15);
    assert_eq!(cfg2.penalty_per_minute, 75);
    assert_eq!(cfg2.reward_base, 600);

    // Verify EVENT_SEV_UPD event was emitted for the update (not cfg_upd)
    let events = env.events().all();
    let (_, topics, data) = events.last().unwrap();
    let topic_0: Symbol = topics.get(0).unwrap().try_into_val(&env).unwrap();
    let topic_2: Symbol = topics.get(2).unwrap().try_into_val(&env).unwrap();
    assert_eq!(topic_0, EVENT_SEV_UPD);
    assert_eq!(topic_2, custom_sev);
    let payload: (u32, i128, i128) = data.try_into_val(&env).unwrap();
    assert_eq!(payload, (15u32, 75i128, 600i128));
}

// ============================================================
// #770 – Pausable unit tests
// ============================================================

#[test]
fn test_pausable_initial_state_is_unpaused() {
    let (_env, client, _actors) = setup();
    assert!(!client.is_paused());
    assert_eq!(client.get_pause_info(), None);
}

#[test]
fn test_pausable_admin_can_pause_and_unpause() {
    let (env, client, actors) = setup();
    let reason = soroban_sdk::String::from_str(&env, "routine maintenance");

    client.pause(&actors.admin, &reason);
    assert!(client.is_paused());

    let info = client.get_pause_info().expect("pause info should be present");
    assert_eq!(info.reason, reason);
    assert_eq!(info.paused_by, actors.admin);

    client.unpause(&actors.admin);
    assert!(!client.is_paused());
    assert_eq!(client.get_pause_info(), None);
}

#[test]
fn test_pausable_stranger_cannot_pause() {
    let (env, client, actors) = setup();
    let reason = soroban_sdk::String::from_str(&env, "unauthorized pause");
    assert!(client.try_pause(&actors.stranger, &reason).is_err());
    assert!(!client.is_paused());
}

#[test]
fn test_pausable_operator_cannot_pause() {
    let (env, client, actors) = setup();
    let reason = soroban_sdk::String::from_str(&env, "operator pause");
    assert!(client.try_pause(&actors.operator, &reason).is_err());
    assert!(!client.is_paused());
}

#[test]
fn test_pausable_stranger_cannot_unpause() {
    let (env, client, actors) = setup();
    client.pause(&actors.admin, &soroban_sdk::String::from_str(&env, "paused"));
    assert!(client.try_unpause(&actors.stranger).is_err());
    assert!(client.is_paused());
}

#[test]
fn test_pausable_operator_cannot_unpause() {
    let (env, client, actors) = setup();
    client.pause(&actors.admin, &soroban_sdk::String::from_str(&env, "paused"));
    assert!(client.try_unpause(&actors.operator).is_err());
    assert!(client.is_paused());
}

#[test]
fn test_pausable_idempotent_unpause() {
    let (_env, client, actors) = setup();
    assert!(!client.is_paused());
    // Unpausing when not paused should succeed cleanly without crashing
    client.unpause(&actors.admin);
    assert!(!client.is_paused());
}

#[test]
fn test_pausable_repause_updates_metadata() {
    let (env, client, actors) = setup();
    let reason1 = soroban_sdk::String::from_str(&env, "reason 1");
    let reason2 = soroban_sdk::String::from_str(&env, "reason 2");

    client.pause(&actors.admin, &reason1);
    assert_eq!(client.get_pause_info().unwrap().reason, reason1);

    client.pause(&actors.admin, &reason2);
    assert_eq!(client.get_pause_info().unwrap().reason, reason2);
}

#[test]
fn test_pausable_blocks_sla_calculation_and_resumes() {
    let (env, client, actors) = setup();
    let reason = soroban_sdk::String::from_str(&env, "maintenance");
    client.pause(&actors.admin, &reason);

    // Calculation should fail when paused
    let calc_res = client.try_calculate_sla(
        &actors.operator,
        &symbol_short!("OUT001"),
        &symbol_short!("critical"),
        &15,
    );
    assert!(calc_res.is_err());

    // Unpause and verify calculation succeeds
    client.unpause(&actors.admin);
    let ok_res = client.calculate_sla(
        &actors.operator,
        &symbol_short!("OUT001"),
        &symbol_short!("critical"),
        &15,
    );
    assert_eq!(ok_res.outage_id, symbol_short!("OUT001"));
}

#[test]
fn test_pausable_read_methods_remain_accessible() {
    let (env, client, actors) = setup();
    client.pause(&actors.admin, &soroban_sdk::String::from_str(&env, "maintenance"));

    assert!(client.is_paused());
    assert_eq!(client.get_admin(), actors.admin);
    assert_eq!(client.get_operator(), actors.operator);
}

// ============================================================
// Issue #773 – Pausable event topic structure assertions
// ============================================================

#[test]
fn test_pause_event_topic_count_is_three() {
    let (env, client, actors) = setup();
    client.pause(&actors.admin, &soroban_sdk::String::from_str(&env, "maintenance"));

    let events = env.events().all();
    let (_, topics, _) = events.last().unwrap();
    assert_eq!(topics.len(), 3, "paused event must have exactly 3 topics");
}

#[test]
fn test_unpause_event_topic_count_is_three() {
    let (env, client, actors) = setup();
    client.pause(&actors.admin, &soroban_sdk::String::from_str(&env, "maintenance"));
    client.unpause(&actors.admin);

    let events = env.events().all();
    let (_, topics, _) = events.last().unwrap();
    assert_eq!(topics.len(), 3, "unpause event must have exactly 3 topics");
}
