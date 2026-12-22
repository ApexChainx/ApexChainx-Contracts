//! Error-classification helpers for backend bridge consumers.
//!
//! Each function tests whether a given `SLAError` matches a specific variant.
//! Backend consumers use these for error-type dispatch without matching on
//! the raw enum discriminant.
//!
//! # Related documentation
//!
//! - [`SLAError`] definition and discriminants: `src/lib.rs`
//! - Error domain conventions: `docs/ERROR_DOMAIN_CONVENTION.md`
//! - Failure taxonomy: `docs/FAILURE_TAXONOMY.md`
//! - Error validation and security CI: `docs/ERRORS_VALIDATION_AND_SECURITY_CI.md`
//!
//! # Error catalog (machine-readable mapping)
//!
//! The table below is the canonical mapping between the numeric `SLAError`
//! discriminant (as returned on-chain / in `u32` form), the Rust variant name,
//! the domain it belongs to, and the matcher helper exported by this module.
//! Numeric codes are stable: they are asserted by
//! `tests::test_error_codes_are_stable` and must not be renumbered.
//!
//! | Code | Rust variant | Domain | Matcher helper |
//! |-----:|--------------|--------|----------------|
//! | 1 | `AlreadyInitialized` | lifecycle | [`is_already_initialized`] |
//! | 2 | `NotInitialized` | lifecycle | [`is_not_initialized`] |
//! | 3 | `Unauthorized` | auth | [`is_unauthorized`] |
//! | 4 | `ConfigNotFound` | config | [`is_config_not_found`] |
//! | 5 | `VersionMismatch` | config | [`is_version_mismatch`] |
//! | 6 | `ContractPaused` | lifecycle | [`is_contract_paused`] |
//! | 7 | `NoPendingTransfer` | lifecycle | [`is_no_pending_transfer`] |
//! | 8 | `InvalidThreshold` | validation | [`is_invalid_threshold`] |
//! | 9 | `InvalidPenalty` | validation | [`is_invalid_penalty`] |
//! | 10 | `InvalidReward` | validation | [`is_invalid_reward`] |
//! | 11 | `InvalidSeverity` | validation | [`is_invalid_severity`] |
//! | 12 | `RetentionLimitOutOfRange` | validation | [`is_retention_limit_out_of_range`] |
//! | 13 | `DuplicateOutageInput` | validation | [`is_duplicate_outage_input`] |
//! | 14 | `InvalidPenaltyAmount` | validation | [`is_invalid_penalty_amount`] |
//! | 15 | `InvalidRewardAmount` | validation | [`is_invalid_reward_amount`] |
//! | 16 | `ConfigFrozen` | config | [`is_config_frozen`] |
//! | 17 | `InvalidInput` | validation | [`is_invalid_input`] |
//! | 18 | `SeverityNotInSet` | validation | [`is_severity_not_in_set`] |
//! | 19 | `OutageRecalcLimit` | limits | [`is_outage_recalc_limit`] |
//! | 20 | `ProposalExpired` | governance | [`is_proposal_expired`] |
//! | 21 | `AdminRenounced` | governance | [`is_admin_renounced`] |
//! | 22 | `ExposureOverflow` | limits | [`is_exposure_overflow`] |
//!
//! The same mapping as JSON, suitable for embedding in backend error catalogs:
//!
//! ```json
//! {
//!   "1":  { "variant": "AlreadyInitialized",       "domain": "lifecycle",  "matcher": "is_already_initialized" },
//!   "2":  { "variant": "NotInitialized",           "domain": "lifecycle",  "matcher": "is_not_initialized" },
//!   "3":  { "variant": "Unauthorized",             "domain": "auth",       "matcher": "is_unauthorized" },
//!   "4":  { "variant": "ConfigNotFound",           "domain": "config",     "matcher": "is_config_not_found" },
//!   "5":  { "variant": "VersionMismatch",          "domain": "config",     "matcher": "is_version_mismatch" },
//!   "6":  { "variant": "ContractPaused",           "domain": "lifecycle",  "matcher": "is_contract_paused" },
//!   "7":  { "variant": "NoPendingTransfer",        "domain": "lifecycle",  "matcher": "is_no_pending_transfer" },
//!   "8":  { "variant": "InvalidThreshold",         "domain": "validation", "matcher": "is_invalid_threshold" },
//!   "9":  { "variant": "InvalidPenalty",           "domain": "validation", "matcher": "is_invalid_penalty" },
//!   "10": { "variant": "InvalidReward",            "domain": "validation", "matcher": "is_invalid_reward" },
//!   "11": { "variant": "InvalidSeverity",          "domain": "validation", "matcher": "is_invalid_severity" },
//!   "12": { "variant": "RetentionLimitOutOfRange", "domain": "validation", "matcher": "is_retention_limit_out_of_range" },
//!   "13": { "variant": "DuplicateOutageInput",     "domain": "validation", "matcher": "is_duplicate_outage_input" },
//!   "14": { "variant": "InvalidPenaltyAmount",     "domain": "validation", "matcher": "is_invalid_penalty_amount" },
//!   "15": { "variant": "InvalidRewardAmount",      "domain": "validation", "matcher": "is_invalid_reward_amount" },
//!   "16": { "variant": "ConfigFrozen",             "domain": "config",     "matcher": "is_config_frozen" },
//!   "17": { "variant": "InvalidInput",             "domain": "validation", "matcher": "is_invalid_input" },
//!   "18": { "variant": "SeverityNotInSet",         "domain": "validation", "matcher": "is_severity_not_in_set" },
//!   "19": { "variant": "OutageRecalcLimit",        "domain": "limits",     "matcher": "is_outage_recalc_limit" },
//!   "20": { "variant": "ProposalExpired",          "domain": "governance", "matcher": "is_proposal_expired" },
//!   "21": { "variant": "AdminRenounced",           "domain": "governance", "matcher": "is_admin_renounced" },
//!   "22": { "variant": "ExposureOverflow",         "domain": "limits",     "matcher": "is_exposure_overflow" }
//! }
//! ```
//!
//! # Backend usage example
//!
//! Dispatch on the helpers instead of matching the raw discriminant:
//!
//! ```ignore
//! use apexchainx_calculator::error_responses::*;
//! use apexchainx_calculator::SLAError;
//!
//! fn classify(err: &SLAError) -> &'static str {
//!     if is_unauthorized(err) {
//!         "auth"
//!     } else if is_config_frozen(err) || is_config_not_found(err) {
//!         "config"
//!     } else if is_invalid_threshold(err) || is_invalid_input(err) {
//!         "validation"
//!     } else if is_exposure_overflow(err) || is_outage_recalc_limit(err) {
//!         "limits"
//!     } else if is_proposal_expired(err) || is_admin_renounced(err) {
//!         "governance"
//!     } else {
//!         "lifecycle"
//!     }
//! }
//! ```
//!
//! Run the catalog and matcher tests with:
//!
//! ```sh
//! cargo test --lib error_responses
//! ```

use crate::SLAError;

/// Returns `true` if the error is `AlreadyInitialized`.
pub fn is_already_initialized(err: &SLAError) -> bool {
    matches!(err, SLAError::AlreadyInitialized)
}

/// Returns `true` if the error is `NotInitialized`.
pub fn is_not_initialized(err: &SLAError) -> bool {
    matches!(err, SLAError::NotInitialized)
}

/// Returns `true` if the error is `Unauthorized`.
pub fn is_unauthorized(err: &SLAError) -> bool {
    matches!(err, SLAError::Unauthorized)
}

/// Returns `true` if the error is `ConfigNotFound`.
pub fn is_config_not_found(err: &SLAError) -> bool {
    matches!(err, SLAError::ConfigNotFound)
}

/// Returns `true` if the error is `VersionMismatch`.
pub fn is_version_mismatch(err: &SLAError) -> bool {
    matches!(err, SLAError::VersionMismatch)
}

/// Returns `true` if the error is `ContractPaused`.
pub fn is_contract_paused(err: &SLAError) -> bool {
    matches!(err, SLAError::ContractPaused)
}

/// Returns `true` if the error is `NoPendingTransfer`.
pub fn is_no_pending_transfer(err: &SLAError) -> bool {
    matches!(err, SLAError::NoPendingTransfer)
}

/// Returns `true` if the error is `InvalidThreshold`.
pub fn is_invalid_threshold(err: &SLAError) -> bool {
    matches!(err, SLAError::InvalidThreshold)
}

/// Returns `true` if the error is `InvalidPenalty`.
pub fn is_invalid_penalty(err: &SLAError) -> bool {
    matches!(err, SLAError::InvalidPenalty)
}

/// Returns `true` if the error is `InvalidReward`.
pub fn is_invalid_reward(err: &SLAError) -> bool {
    matches!(err, SLAError::InvalidReward)
}

/// Returns `true` if the error is `InvalidSeverity`.
pub fn is_invalid_severity(err: &SLAError) -> bool {
    matches!(err, SLAError::InvalidSeverity)
}

/// Returns `true` if the error is `RetentionLimitOutOfRange`.
pub fn is_retention_limit_out_of_range(err: &SLAError) -> bool {
    matches!(err, SLAError::RetentionLimitOutOfRange)
}

/// Returns `true` if the error is `DuplicateOutageInput`.
pub fn is_duplicate_outage_input(err: &SLAError) -> bool {
    matches!(err, SLAError::DuplicateOutageInput)
}

/// Returns `true` if the error is `InvalidPenaltyAmount`.
pub fn is_invalid_penalty_amount(err: &SLAError) -> bool {
    matches!(err, SLAError::InvalidPenaltyAmount)
}

/// Returns `true` if the error is `InvalidRewardAmount`.
pub fn is_invalid_reward_amount(err: &SLAError) -> bool {
    matches!(err, SLAError::InvalidRewardAmount)
}

/// Returns `true` if the error is `ConfigFrozen`.
pub fn is_config_frozen(err: &SLAError) -> bool {
    matches!(err, SLAError::ConfigFrozen)
}

/// Returns `true` if the error is `InvalidInput`.
pub fn is_invalid_input(err: &SLAError) -> bool {
    matches!(err, SLAError::InvalidInput)
}

/// Returns `true` if the error is `SeverityNotInSet`.
pub fn is_severity_not_in_set(err: &SLAError) -> bool {
    matches!(err, SLAError::SeverityNotInSet)
}

/// Returns `true` if the error is `OutageRecalcLimit`.
pub fn is_outage_recalc_limit(err: &SLAError) -> bool {
    matches!(err, SLAError::OutageRecalcLimit)
}

/// Returns `true` if the error is `ProposalExpired`.
pub fn is_proposal_expired(err: &SLAError) -> bool {
    matches!(err, SLAError::ProposalExpired)
}

/// Returns `true` if the error is `AdminRenounced`. (#406)
pub fn is_admin_renounced(err: &SLAError) -> bool {
    matches!(err, SLAError::AdminRenounced)
}

/// Returns `true` if the error is `ExposureOverflow`. (SC-W5-047)
pub fn is_exposure_overflow(err: &SLAError) -> bool {
    matches!(err, SLAError::ExposureOverflow)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SLAError;

    #[test]
    fn test_error_response_matchers_map_expected_variants() {
        assert!(is_already_initialized(&SLAError::AlreadyInitialized));
        assert!(is_not_initialized(&SLAError::NotInitialized));
        assert!(is_unauthorized(&SLAError::Unauthorized));
        assert!(is_config_not_found(&SLAError::ConfigNotFound));
        assert!(is_version_mismatch(&SLAError::VersionMismatch));
        assert!(is_contract_paused(&SLAError::ContractPaused));
        assert!(is_no_pending_transfer(&SLAError::NoPendingTransfer));
        assert!(is_invalid_threshold(&SLAError::InvalidThreshold));
        assert!(is_invalid_penalty(&SLAError::InvalidPenalty));
        assert!(is_invalid_reward(&SLAError::InvalidReward));
        assert!(is_invalid_severity(&SLAError::InvalidSeverity));
        assert!(is_retention_limit_out_of_range(&SLAError::RetentionLimitOutOfRange));
        assert!(is_duplicate_outage_input(&SLAError::DuplicateOutageInput));
        assert!(is_invalid_penalty_amount(&SLAError::InvalidPenaltyAmount));
        assert!(is_invalid_reward_amount(&SLAError::InvalidRewardAmount));
        assert!(is_config_frozen(&SLAError::ConfigFrozen));
        assert!(is_invalid_input(&SLAError::InvalidInput));
        assert!(is_severity_not_in_set(&SLAError::SeverityNotInSet));
        assert!(is_outage_recalc_limit(&SLAError::OutageRecalcLimit));
        assert!(is_proposal_expired(&SLAError::ProposalExpired));
        assert!(is_admin_renounced(&SLAError::AdminRenounced));
        assert!(is_exposure_overflow(&SLAError::ExposureOverflow));
    }

    #[test]
    fn test_error_response_matchers_reject_wrong_variant() {
        let err = SLAError::Unauthorized;
        assert!(!is_not_initialized(&err));
        assert!(!is_contract_paused(&err));
        assert!(!is_invalid_input(&err));
        assert!(is_unauthorized(&err));
    }

    #[test]
    fn test_error_codes_are_stable() {
        assert_eq!(SLAError::AlreadyInitialized as u32, 1);
        assert_eq!(SLAError::InvalidThreshold as u32, 8);
        assert_eq!(SLAError::ExposureOverflow as u32, 22);
    }

    #[test]
    fn test_info_policy_and_config_hash() {
        use crate::{deployment_policy::DeploymentPolicy, SLACalculatorContract, SLACalculatorContractClient};
        use soroban_sdk::{symbol_short, testutils::Address as _, testutils::Ledger as _, Address, Env};
        let env = Env::default();
        env.mock_all_auths();
        let id = env.register_contract(None, SLACalculatorContract);
        let client = SLACalculatorContractClient::new(&env, &id);
        assert_eq!(client.try_get_contract_info().err(), Some(Ok(SLAError::NotInitialized)));
        let admin = Address::generate(&env);
        client.initialize(&admin, &Address::generate(&env));
        // Rewriting identical values keeps the hash; a real change moves it.
        let hash = client.get_config_version_hash();
        client.set_config(&admin, &symbol_short!("critical"), &15, &100, &750);
        assert_eq!(client.get_config_version_hash(), hash);
        client.set_config(&admin, &symbol_short!("critical"), &14, &100, &750);
        assert_ne!(client.get_config_version_hash(), hash);
        assert_eq!(client.get_last_config_update().unwrap().actor, Some(admin));
        env.ledger().set_protocol_version(DeploymentPolicy::REQUIRED_PROTOCOL_VERSION - 1);
        assert!(!DeploymentPolicy::verify_deployment_compatibility(&env));
    }
}
