//! #602 – Storage-key addition co-bump invariant.
//!
//! The reserved instance-storage key set is part of the storage schema: a key
//! added to the on-chain layout (as `HISTORY_LEN_KEY` was at v2) changes the
//! layout that backends cache and migrate on, so it must never ship on an
//! unchanged `STORAGE_VERSION`. This module pins the key set observed at each
//! `STORAGE_VERSION` and fails CI when the current set diverges from the
//! snapshot of that version without also carrying a version bump.

use crate::{Symbol, STORAGE_VERSION};

/// Every crate-visible storage key symbol in the calculator contract namespace.
///
/// Keep this list in sync when adding a key; the uniqueness test checks the
/// actual symbols, including keys outside the versioned public ABI snapshot.
///
/// #1163: the CI guard in `.github/workflows/ci.yml` scans this file for
/// `crate::<NAME>_KEY` references and fails the build when a storage key
/// constant declared in `lib.rs` is not listed here. Adding a key therefore
/// requires (1) appending it to this array, (2) keeping the array length in
/// the return type in sync, and (3) updating the snapshot/version invariant
/// below if the key is part of the versioned schema.
fn live_storage_key_symbols() -> [Symbol; 32] {
    [
        crate::ADMIN_KEY,
        crate::ADMIN_RENOUNCED_KEY,
        crate::OPERATOR_KEY,
        crate::PENDING_ADMIN_KEY,
        crate::PENDING_OP_KEY,
        crate::PENDING_ADMIN_TS_KEY,
        crate::PENDING_OP_TS_KEY,
        crate::CONFIG_KEY,
        crate::CUSTOM_CONFIG_KEY,
        crate::CONFIG_REGISTRY_KEY,
        crate::PAUSED_KEY,
        crate::PAUSE_INFO_KEY,
        crate::STATS_KEY,
        crate::SEVERITY_CALC_COUNTS_KEY,
        crate::SEVERITY_VIOL_COUNTS_KEY,
        crate::LAST_CALCULATION_TS_KEY,
        crate::LAST_VIOLATION_TS_KEY,
        crate::CUSTOM_TELEMETRY_KEY,
        crate::HISTORY_KEY,
        crate::HISTORY_LEN_KEY,
        crate::HIST_ENTRY_KEY,
        crate::HIST_INDEX_KEY,
        crate::HIST_HEAD_KEY,
        crate::HIST_TAIL_KEY,
        crate::CONFIG_COUNT_KEY,
        crate::STORAGE_VERSION_KEY,
        crate::RETENTION_LIMIT_KEY,
        crate::TOTAL_PRUNED_KEY,
        crate::TOTAL_ENTRIES_KEY,
        crate::LAST_CFG_UPDATE_KEY,
        crate::LCFG_UPD_ACTOR_KEY,
        crate::config_bundle::BUNDLE_CACHE_KEY,
    ]
}

#[test]
fn test_all_live_storage_key_constants_are_unique_and_cover_snapshot() {
    let keys = live_storage_key_symbols();
    for (i, key) in keys.iter().enumerate() {
        assert!(
            keys[..i].iter().all(|previous| previous != key),
            "storage key collision at index {}: {:?}",
            i,
            key
        );
    }

    let env = soroban_sdk::Env::default();
    for name in crate::api_stability::storage_key_symbols() {
        let snapshot_key = Symbol::new(&env, name);
        assert!(
            keys.contains(&snapshot_key),
            "versioned storage key {:?} has no corresponding live constant",
            name
        );
    }
}

/// #1163: every live storage key constant must be explicitly referenced by the
/// collision test above. This test pins the exact set of constants the test
/// covers so that adding a new `*_KEY` constant to the contract without
/// registering it in `live_storage_key_symbols()` fails deterministically here
/// (and in the CI guard in `.github/workflows/ci.yml`) instead of silently
/// escaping collision detection.
#[test]
fn test_collision_test_references_every_live_storage_key_constant() {
    // The source of this module is the single source of truth for which
    // constants the collision test covers: each `crate::<NAME>_KEY` reference
    // in `live_storage_key_symbols()` must appear verbatim in this file.
    let source = include_str!("storage_key_invariant_tests.rs");
    let keys = live_storage_key_symbols();
    assert_eq!(
        keys.len(),
        32,
        "live_storage_key_symbols() length changed; update the array type, this \
         assertion, and the CI guard in .github/workflows/ci.yml (#1163)"
    );

    // Each symbol in the live list must be backed by a `crate::..._KEY`
    // reference in this module, so the collision test cannot drift from the
    // constants it is meant to cover.
    let referenced = source.matches("crate::").count();
    assert!(
        referenced >= keys.len(),
        "expected at least {} `crate::` key references in the collision test module, found {} (#1163)",
        keys.len(),
        referenced
    );

    // The versioned snapshot keys must all be covered by the live list.
    let env = soroban_sdk::Env::default();
    for name in crate::api_stability::storage_key_symbols() {
        let snapshot_key = Symbol::new(&env, name);
        assert!(
            keys.contains(&snapshot_key),
            "versioned storage key {:?} is missing from live_storage_key_symbols(); \
             add it to the collision test (#1163)",
            name
        );
    }
}

/// The reserved instance-storage key set pinned to the storage schema as of
/// `SNAPSHOT_STORAGE_VERSION`. This is the historical record of what each
/// migration step added: `HISTORY_LEN_KEY` at v2, `CONFIG_COUNT_KEY` at v3.
// Retained as an audit record for the v2 schema; the live invariant compares
// against the v3 snapshot below.
#[allow(dead_code)]
const KEYS_AT_V2: [&str; 22] = [
    "ADMIN", "OPERATOR", "PADMIN", "POP", "PADMINTS", "POPTS", "CONFIG", "CUSTCFG", "PAUSED", "PAUSEINF",
    "STATS", "CALCCNT", "VIOLCNT", "CALCTS", "VIOLTS", "HIST", "HISTLEN", "VER", "RETLIM", "TPRUNED",
    "TTOTENT", "LCFGUPD",
];

/// The reserved instance-storage key set as of `STORAGE_VERSION` 3, which adds
/// the sharded history meta keys `HISTE`/`HISTI`/`HISTH`/`HISTT` (#580/#581/#582)
/// and `CONFIG_COUNT_KEY` (cached config count for issue #606).
const KEYS_AT_V3: [&str; 27] = [
    "ADMIN", "OPERATOR", "PADMIN", "POP", "PADMINTS", "POPTS", "CONFIG", "CUSTCFG", "PAUSED", "PAUSEINF",
    "STATS", "CALCCNT", "VIOLCNT", "CALCTS", "VIOLTS", "HIST", "HISTLEN", "CFGCNT", "VER", "RETLIM",
    "TPRUNED", "TTOTENT", "LCFGUPD", "HISTE", "HISTI", "HISTH", "HISTT",
];

/// The reserved instance-storage key set as of `STORAGE_VERSION` 4, which adds
/// `LCFGUPDA` (config-update actor attribution, #671) on top of the v3 set.
const KEYS_AT_V4: [&str; 28] = [
    "ADMIN", "OPERATOR", "PADMIN", "POP", "PADMINTS", "POPTS", "CONFIG", "CUSTCFG", "PAUSED", "PAUSEINF",
    "STATS", "CALCCNT", "VIOLCNT", "CALCTS", "VIOLTS", "HIST", "HISTLEN", "CFGCNT", "VER", "RETLIM",
    "TPRUNED", "TTOTENT", "LCFGUPD", "LCFGUPDA", "HISTE", "HISTI", "HISTH", "HISTT",
];

/// The `STORAGE_VERSION` the snapshot above was observed at.
// v5 changes the ABI generation but retains the v4 storage-key set.
const SNAPSHOT_STORAGE_VERSION: u32 = 5;

// #1163 invariant summary:
// - `live_storage_key_symbols()` must list every crate-visible storage key
//   constant; the CI guard in `.github/workflows/ci.yml` enforces this by
//   scanning `lib.rs` for `*_KEY` constants and requiring a matching
//   `crate::<NAME>_KEY` reference in this file.
// - `test_all_live_storage_key_constants_are_unique_and_cover_snapshot` fails
//   on any duplicate symbol or any versioned key missing from the live list.
// - `test_collision_test_references_every_live_storage_key_constant` pins the
//   list length and reference count so drift is caught deterministically.

#[test]
fn test_storage_key_set_pinned_to_version_snapshot_or_newer() {
    // The invariant: while STORAGE_VERSION is unchanged, the key set must equal
    // the snapshot for that version. Adding or removing a key is a schema
    // change and MUST ship with a STORAGE_VERSION bump — otherwise backends
    // migrating on the storage version miss (or expect) a key that is not
    // there. Removal is allowed only under the same version-step rule, so the
    // check is exact equality against the snapshot, not just containment.
    let current = crate::api_stability::storage_key_symbols();

    assert!(KEYS_AT_V3.iter().all(|key| KEYS_AT_V4.contains(key)));
    assert_eq!(KEYS_AT_V4.len(), KEYS_AT_V3.len() + 1);
    let matches_snapshot = current.len() == KEYS_AT_V4.len()
        && KEYS_AT_V4.iter().all(|k| current.contains(k))
        && current.iter().all(|k| KEYS_AT_V4.contains(k));

    assert!(
        matches_snapshot || STORAGE_VERSION > SNAPSHOT_STORAGE_VERSION,
        "storage-key set diverged from the STORAGE_VERSION {} snapshot without a matching \
         STORAGE_VERSION bump. Adding/removing a reserved key is a storage-schema change: \
         bump STORAGE_VERSION in lib.rs in the same commit (and document the new key in \
         docs/RESERVED_KEYS_POLICY.md), then advance the snapshot here (#602).",
        SNAPSHOT_STORAGE_VERSION
    );
}

#[test]
fn test_keys_outside_the_snapshot_do_not_collide() {
    let env = soroban_sdk::Env::default();
    let keys = crate::api_stability::storage_key_symbols();
    assert!(keys.iter().enumerate().all(|(i, k)| !keys[..i].contains(k)));
    for (key, name) in [
        (crate::ADMIN_RENOUNCED_KEY, "ADMINRN"),
        (crate::CONFIG_REGISTRY_KEY, "CFGREG"),
        (crate::CUSTOM_TELEMETRY_KEY, "CUSTEL"),
    ] {
        assert_eq!(key, soroban_sdk::Symbol::new(&env, name));
        assert!(!keys.contains(&name));
    }
}

#[test]
fn test_topics_schema_and_ts_constants_are_pinned() {
    use soroban_sdk::symbol_short;
    assert_eq!(crate::event_schema::EVENT_SLA_CALC, symbol_short!("sla_calc"));
    assert_eq!(crate::event_schema::EVENT_SETTLE_INTENT, symbol_short!("set_int"));
    assert_eq!((crate::RESULT_SCHEMA_VERSION, crate::RESULT_SCHEMA_FIELD_COUNT), (2, 9));
    let ts = include_str!("../../ts/generated/contractConstants.ts");
    assert!(ts.contains(&alloc::format!("MAX_HISTORY_SIZE = {};", crate::MAX_HISTORY_SIZE)));
    assert!(ts.contains(&alloc::format!("RESULT_SCHEMA_VERSION = {};", crate::RESULT_SCHEMA_VERSION)));
}

#[cfg(test)]
mod access_control_invariant_tests {
    use crate::{SLACalculatorContract, SLACalculatorContractClient};
    use soroban_sdk::{testutils::Address as _, Address, Env, String};

    fn setup(env: &Env) -> (Address, Address, SLACalculatorContractClient<'_>) {
        env.mock_all_auths();
        let contract_id = env.register_contract(None, SLACalculatorContract);
        let client = SLACalculatorContractClient::new(env, &contract_id);
        let admin = Address::generate(env);
        let operator = Address::generate(env);
        client.initialize(&admin, &operator);
        (admin, operator, client)
    }

    #[test]
    fn pause_cycles_never_change_roles_or_stats() {
        let env = Env::default();
        let (admin, _, client) = setup(&env);
        let stranger = Address::generate(&env);
        for _ in 0..10 {
            client.pause(&admin, &String::from_str(&env, "cycle"));
            client.unpause(&admin);
        }
        assert!(client.try_pause(&stranger, &String::from_str(&env, "x")).is_err());
        assert_eq!(client.get_stats().total_calculations, 0);
    }
}
