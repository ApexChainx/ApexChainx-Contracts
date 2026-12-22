//! Deployment compatibility verification.
//!
//! This module checks that the ledger environment supports the required
//! minimum protocol version before the contract is considered deployable.
//!
//! `REQUIRED_PROTOCOL_VERSION` is **derived** from
//! `defaults::query_defaults::DEFAULT_PROTOCOL_VERSION`, the single canonical
//! protocol number backing the protocol-version query defaults. Keeping one
//! source of truth means a version bump can never silently drift between the
//! advertised value and the deployment gate (#600).
//!
//! # Policy inputs
//!
//! The policy has no operator-supplied inputs. It reads exactly one value from
//! the environment:
//!
//! - `env.ledger().protocol_version()` — the protocol version of the ledger
//!   the contract is being deployed to (or invoked against).
//!
//! Everything else is a compile-time constant on [`DeploymentPolicy`]:
//!
//! - [`DeploymentPolicy::REQUIRED_PROTOCOL_VERSION`] — the minimum accepted
//!   protocol version, derived from
//!   [`crate::defaults::query_defaults::DEFAULT_PROTOCOL_VERSION`] (see
//!   `defaults/query_defaults.rs`). The two values are kept equal by the
//!   `test_policy_version_equals_canonical_default_never_drifts` test, so a
//!   release that bumps one source without the other fails CI.
//! - [`DeploymentPolicy::DEPLOYMENT_TAG`] — a short release-identification tag
//!   (`v1_rel`) used to label deployments; it does not affect the version
//!   comparison.
//!
//! # Defaults
//!
//! There are no runtime-configurable defaults in this module. The effective
//! minimum protocol version is whatever
//! [`crate::defaults::query_defaults::DEFAULT_PROTOCOL_VERSION`] currently
//! holds; changing it changes both the advertised query default and the
//! deployment gate in lockstep.
//!
//! # Operator-facing failure behavior
//!
//! [`DeploymentPolicy::verify_deployment_compatibility`] returns `true` when
//! `env.ledger().protocol_version() >= REQUIRED_PROTOCOL_VERSION` and `false`
//! otherwise. A `false` result means the target ledger's protocol version is
//! **below** the required minimum: **deployment must not proceed**. Operators
//! should upgrade the target network (or deploy to a network running a
//! supported protocol version) and re-run the check before continuing.
//!
//! # Example
//!
//! Preflight check before deploying (see `docs/DEPLOYMENT_RUNBOOK.md`):
//!
//! ```text
//! soroban contract invoke --id <contract> --fn verify_deployment_compatibility
//! ```
//!
//! A result of `true` clears the gate; `false` blocks the deployment.
//!
//! # Related
//!
//! - `defaults/query_defaults.rs` — canonical `DEFAULT_PROTOCOL_VERSION`.
//! - `docs/DEPLOYMENT_RUNBOOK.md` — operator deployment procedure.
//! - `DeploymentPolicy.md` — deployment policy overview.

use soroban_sdk::{symbol_short, Env, Symbol};

use crate::defaults::query_defaults::DEFAULT_PROTOCOL_VERSION;

/// Deployment policy asserting protocol-version compatibility.
///
/// Used to verify that the target ledger meets minimum version requirements
/// before contract deployment proceeds.
pub struct DeploymentPolicy;

impl DeploymentPolicy {
    /// Minimum protocol version required for deployment.
    ///
    /// Derived from the canonical
    /// [`crate::defaults::query_defaults::DEFAULT_PROTOCOL_VERSION`] (see
    /// `defaults/query_defaults.rs`) so the policy gate and the query-defaults
    /// advertisement can never disagree. The invariant is guarded by the
    /// `test_policy_version_equals_canonical_default_never_drifts` test.
    pub const REQUIRED_PROTOCOL_VERSION: u32 = DEFAULT_PROTOCOL_VERSION;
    /// Deployment tag for release identification (`v1_rel`).
    ///
    /// Informational only; it is not consulted by
    /// [`Self::verify_deployment_compatibility`].
    pub const DEPLOYMENT_TAG: Symbol = symbol_short!("v1_rel");

    /// Verifies that the current ledger protocol version meets the minimum
    /// requirement for this contract.
    ///
    /// Compares `env.ledger().protocol_version()` against
    /// [`Self::REQUIRED_PROTOCOL_VERSION`].
    ///
    /// Returns `true` when deployment can proceed safely, and `false` when the
    /// ledger protocol version is below the required minimum — in which case
    /// **deployment must not proceed** until the target network is upgraded.
    ///
    /// # Example
    ///
    /// ```text
    /// soroban contract invoke --id <contract> --fn verify_deployment_compatibility
    /// ```
    ///
    /// See `docs/DEPLOYMENT_RUNBOOK.md` and `DeploymentPolicy.md` for the
    /// operator procedure.
    pub fn verify_deployment_compatibility(env: &Env) -> bool {
        // Ensure ledger environment supports required minimum protocol version
        let current_protocol = env.ledger().protocol_version();
        current_protocol >= Self::REQUIRED_PROTOCOL_VERSION
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use soroban_sdk::Env;

    #[test]
    fn test_verify_deployment_compatibility_current_ledger_meets_minimum() {
        let env = Env::default();
        // In the test ledger the protocol version is non-negative and defaults
        // above 0, so deployment compatibility must hold.
        assert!(DeploymentPolicy::verify_deployment_compatibility(&env));
    }

    #[test]
    fn test_policy_version_equals_canonical_default_never_drifts() {
        // (#600) Equal-adversity guard: the deployment gate and the public
        // query-defaults value read the same number. If this ever fires, a
        // release bumped one source of the protocol version and forgot the
        // other.
        assert_eq!(
            DeploymentPolicy::REQUIRED_PROTOCOL_VERSION,
            crate::defaults::query_defaults::DEFAULT_PROTOCOL_VERSION
        );
    }
}
