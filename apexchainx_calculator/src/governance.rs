//! Two-step admin and operator transfer governance.//!
//! This module implements the two-step handoff pattern for admin and operator
//! role transfers, plus admin renounce and single-step operator assignment.
//! All functions require the appropriate role authorization and emit versioned
//! governance events for backend audit trails. Re-proposing a role while a
//! proposal is pending replaces the candidate and emits a supersession event
//! (`adm_sup`/`op_sup`) so the pending-slot history stays reconstructable.
//!
//! # Operator Transfer Paths
//!
//! There are two distinct ways to change the operator role:
//!
//! ## Two-step (canonical, preferred)
//!
//! 1. Admin calls `propose_operator` → emits `op_prop` event, stores pending operator.
//! 2. Proposed new operator calls `accept_operator` → emits `op_acc` event, operator is set.
//!
//! This is the **recommended** path because it requires the new operator's explicit
//! consent (`accept_operator` demands `require_auth()` from the proposed address).
//! The event trail (`op_prop` → `op_acc`) provides a clear audit sequence that
//! backend consumers can follow.
//!
//! ## Single-step (legacy break-glass)
//!
//! Admin calls `set_operator` → emits `op_set` event, operator is set immediately.
//! If an operator proposal is pending, it is cancelled first (with an `op_can`
//! event) so the stale handoff can never override the single-step decision. (#569)
//!
//! This path does **not** require the new operator's consent or signature. It was
//! introduced in the #28-era before the two-step handoff (#64) existed and is
//! retained as a break-glass mechanism for emergency operator replacement.
//!
//! **Security note:** Because `set_operator` bypasses new-operator consent, a
//! compromised admin could install an operator silently. Consumers that need to
//! distinguish consented from non-consented operator changes must check the
//! event name: `op_set` = single-step (no consent), `op_prop`+`op_acc` =
//! two-step (consent obtained).
//!
//! Both paths are gated by `require_not_frozen()` and the admin role check.
//!
//! # Operator Transfer Paths
//!
//! There are two distinct ways to change the operator role:
//!
//! ## Two-step (canonical, preferred)
//!
//! 1. Admin calls `propose_operator` → emits `op_prop` event, stores pending operator.
//! 2. Proposed new operator calls `accept_operator` → emits `op_acc` event, operator is set.
//!
//! This is the **recommended** path because it requires the new operator's explicit
//! consent (`accept_operator` demands `require_auth()` from the proposed address).
//! The event trail (`op_prop` → `op_acc`) provides a clear audit sequence that
//! backend consumers can follow.
//!
//! ## Single-step (legacy break-glass)
//!
//! Admin calls `set_operator` → emits `op_set` event, operator is set immediately.
//! If an operator proposal is pending, it is cancelled first (with an `op_can`
//! event) so the stale handoff can never override the single-step decision. (#569)
//!
//! This path does **not** require the new operator's consent or signature. It was
//! introduced in the #28-era before the two-step handoff (#64) existed and is
//! retained as a break-glass mechanism for emergency operator replacement.
//!
//! **Security note:** Because `set_operator` bypasses new-operator consent, a
//! compromised admin could install an operator silently. Consumers that need to
//! distinguish consented from non-consented operator changes must check the
//! event name: `op_set` = single-step (no consent), `op_prop`+`op_acc` =
//! two-step (consent obtained).
//!

use soroban_sdk::{Address, Env, Symbol};

use crate::{
    SLAError, ADMIN_KEY, EVENT_ADMIN_ACC, EVENT_ADMIN_CAN, EVENT_ADMIN_PROP, EVENT_ADMIN_REN,
    EVENT_ADMIN_SUP, EVENT_ADMIN_XP, EVENT_OP_ACC, EVENT_OP_CAN, EVENT_OP_PROP, EVENT_OP_SET, EVENT_OP_SUP,
    EVENT_OP_XP, OPERATOR_KEY, PENDING_ADMIN_KEY, PENDING_ADMIN_TS_KEY, PENDING_OP_KEY, PENDING_OP_TS_KEY,
};

/// Window (in ledger seconds) after which a pending admin or operator proposal
/// expires. Both role handoffs share this single named constant (#572) instead
/// of duplicating magic values per call site, so the expiry semantic is stated
/// in exactly one place; boundary tests pin the behavior at window ± 1 second.
pub(crate) const PROPOSAL_EXPIRY_WINDOW: u64 = 90 * 24 * 60 * 60;

/// Requires that the stored proposal is still within its expiry window.
///
/// A lapsed proposal emits a failed-call diagnostic and returns ProposalExpired.
/// Soroban rolls back key removal on error; cancellation or replacement must
/// clear the pending slot. Repeated failed accepts can repeat the diagnostic.
fn require_proposal_valid(
    env: &Env,
    caller: &Address,
    pending_key: Symbol,
    ts_key: Symbol,
    expiry_event: Symbol,
) -> Result<(), SLAError> {
    let proposed: u64 = env
        .storage()
        .instance()
        .get(&ts_key)
        .ok_or(SLAError::NoPendingTransfer)?;
    let now = env.ledger().timestamp();
    if now.saturating_sub(proposed) <= PROPOSAL_EXPIRY_WINDOW {
        return Ok(());
    }
    let stale: Option<Address> = env.storage().instance().get(&pending_key);
    if let Some(stale) = stale {
        // The `expiry_event` passed in is EVENT_ADMIN_XP for the admin handoff
        // and EVENT_OP_XP for the operator handoff — the emit-site audit in
        // event_schema.rs (`test_every_declared_event_has_an_emit_site`) picks
        // both names up from this publish site.
        env.events().publish(
            (
                expiry_event.clone(),
                crate::event_schema::event_version(expiry_event),
                caller.clone(),
            ),
            (stale,),
        );
    }
    env.storage().instance().remove(&pending_key);
    env.storage().instance().remove(&ts_key);
    Err(SLAError::ProposalExpired)
}

/// Two-step admin handoff invariant: the proposed admin must be a party
/// distinct from the existing admin AND distinct from the caller. Both
/// violations are rejected by this single guard (#571) so the invariant is
/// stated once and cannot drift across call sites.
fn require_new_admin_distinct(
    caller: &Address,
    current_admin: &Address,
    new_admin: &Address,
) -> Result<(), SLAError> {
    if new_admin == current_admin || new_admin == caller {
        return Err(SLAError::InvalidInput);
    }
    Ok(())
}

/// Proposes a new admin. The current admin initiates; the new admin must
/// call `accept_admin` to complete the transfer.
pub fn propose_admin(env: &Env, caller: &Address, new_admin: &Address) -> Result<(), SLAError> {
    crate::SLACalculatorContract::check_version(env)?;
    crate::config_freeze::require_not_frozen(env)?;
    let current_admin = crate::SLACalculatorContract::require_admin_address(env, caller)?;
    require_new_admin_distinct(caller, &current_admin, new_admin)?;
    let superseded: Option<Address> = env.storage().instance().get(&PENDING_ADMIN_KEY);
    env.storage().instance().set(&PENDING_ADMIN_KEY, new_admin);
    env.storage()
        .instance()
        .set(&PENDING_ADMIN_TS_KEY, &env.ledger().timestamp());
    if let Some(previous) = superseded {
        // A re-proposal supersedes the pending candidate. Publish the
        // supersession first so the event stream records the replacement
        // before the new proposal, letting consumers reconstruct the slot.
        env.events().publish(
            (
                EVENT_ADMIN_SUP,
                crate::event_schema::event_version(EVENT_ADMIN_SUP),
                caller.clone(),
            ),
            (previous, new_admin.clone()),
        );
    }
    env.events().publish(
        (
            EVENT_ADMIN_PROP,
            crate::event_schema::event_version(EVENT_ADMIN_PROP),
            caller.clone(),
        ),
        (new_admin.clone(),),
    );
    Ok(())
}

/// Accepts a pending admin transfer. Must be called by the proposed new admin.
pub fn accept_admin(env: &Env, caller: &Address) -> Result<(), SLAError> {
    crate::SLACalculatorContract::check_version(env)?;
    crate::config_freeze::require_not_frozen(env)?;
    caller.require_auth();
    let pending: Address = env
        .storage()
        .instance()
        .get(&PENDING_ADMIN_KEY)
        .ok_or(SLAError::NoPendingTransfer)?;
    require_proposal_valid(
        env,
        caller,
        PENDING_ADMIN_KEY,
        PENDING_ADMIN_TS_KEY,
        EVENT_ADMIN_XP,
    )?;
    if *caller != pending {
        return Err(SLAError::Unauthorized);
    }
    env.storage().instance().set(&ADMIN_KEY, caller);
    env.storage().instance().remove(&PENDING_ADMIN_KEY);
    env.storage().instance().remove(&PENDING_ADMIN_TS_KEY);
    env.events().publish(
        (
            EVENT_ADMIN_ACC,
            crate::event_schema::event_version(EVENT_ADMIN_ACC),
            caller.clone(),
        ),
        (),
    );
    Ok(())
}

/// Cancels a pending admin proposal. Only the current admin may cancel.
pub fn cancel_admin_proposal(env: &Env, caller: &Address) -> Result<(), SLAError> {
    crate::SLACalculatorContract::check_version(env)?;
    crate::config_freeze::require_not_frozen(env)?;
    crate::SLACalculatorContract::require_admin(env, caller)?;
    if !env.storage().instance().has(&PENDING_ADMIN_KEY) {
        return Err(SLAError::NoPendingTransfer);
    }
    env.storage().instance().remove(&PENDING_ADMIN_KEY);
    env.storage().instance().remove(&PENDING_ADMIN_TS_KEY);
    env.events().publish(
        (
            EVENT_ADMIN_CAN,
            crate::event_schema::event_version(EVENT_ADMIN_CAN),
            caller.clone(),
        ),
        (),
    );
    Ok(())
}

/// Returns the pending admin address, if any.
pub fn get_pending_admin(env: &Env) -> Result<Option<Address>, SLAError> {
    crate::SLACalculatorContract::check_version(env)?;
    Ok(env.storage().instance().get(&PENDING_ADMIN_KEY))
}

/// Proposes a new operator. The current admin initiates; the new operator
/// must call `accept_operator` to complete the handoff.
///
/// This is step 1 of the canonical two-step operator transfer. The proposed
/// operator must call `accept_operator` (requiring their explicit consent via
/// `require_auth()`) before the transfer completes. This ensures the new
/// operator agrees to assume the role.
///
/// Emits an `op_prop` event carrying `(new_operator,)` in the payload.
/// If a previous proposal exists, it is **superseded** rather than silently
/// overwritten: an `op_sup` event carrying `(superseded_operator,
/// new_operator)` is published first, then the `op_prop` event follows. This
/// lets indexers key on `op_sup` so the pending-slot history stays fully
/// reconstructable. (#570)
pub fn propose_operator(env: &Env, caller: &Address, new_operator: &Address) -> Result<(), SLAError> {
    crate::SLACalculatorContract::check_version(env)?;
    crate::config_freeze::require_not_frozen(env)?;
    crate::SLACalculatorContract::require_admin(env, caller)?;
    let superseded: Option<Address> = env.storage().instance().get(&PENDING_OP_KEY);
    env.storage().instance().set(&PENDING_OP_KEY, new_operator);
    env.storage()
        .instance()
        .set(&PENDING_OP_TS_KEY, &env.ledger().timestamp());
    if let Some(previous) = superseded {
        env.events().publish(
            (
                EVENT_OP_SUP,
                crate::event_schema::event_version(EVENT_OP_SUP),
                caller.clone(),
            ),
            (previous, new_operator.clone()),
        );
    }
    env.events().publish(
        (
            EVENT_OP_PROP,
            crate::event_schema::event_version(EVENT_OP_PROP),
            caller.clone(),
        ),
        (new_operator.clone(),),
    );
    Ok(())
}

/// Accepts a pending operator handoff. Must be called by the proposed new operator.
///
/// This is step 2 of the canonical two-step operator transfer. It requires
/// the caller to be the pending operator (verified by `require_auth()` +
/// address match), ensuring the new operator explicitly consents to the role.
///
/// On success, the operator is set, the pending proposal is cleared, and an
/// `op_acc` event is emitted. Consumers see a `op_prop` → `op_acc` pair in
/// the event stream, confirming a consented handoff.
pub fn accept_operator(env: &Env, caller: &Address) -> Result<(), SLAError> {
    crate::SLACalculatorContract::check_version(env)?;
    crate::config_freeze::require_not_frozen(env)?;
    caller.require_auth();
    let pending: Address = env
        .storage()
        .instance()
        .get(&PENDING_OP_KEY)
        .ok_or(SLAError::NoPendingTransfer)?;
    require_proposal_valid(env, caller, PENDING_OP_KEY, PENDING_OP_TS_KEY, EVENT_OP_XP)?;
    if *caller != pending {
        return Err(SLAError::Unauthorized);
    }
    env.storage().instance().set(&OPERATOR_KEY, caller);
    env.storage().instance().remove(&PENDING_OP_KEY);
    env.storage().instance().remove(&PENDING_OP_TS_KEY);
    env.events().publish(
        (
            EVENT_OP_ACC,
            crate::event_schema::event_version(EVENT_OP_ACC),
            caller.clone(),
        ),
        (),
    );
    Ok(())
}

/// Cancels a pending operator proposal. Only the current admin may cancel.
pub fn cancel_operator_proposal(env: &Env, caller: &Address) -> Result<(), SLAError> {
    crate::SLACalculatorContract::check_version(env)?;
    crate::config_freeze::require_not_frozen(env)?;
    crate::SLACalculatorContract::require_admin(env, caller)?;
    if !env.storage().instance().has(&PENDING_OP_KEY) {
        return Err(SLAError::NoPendingTransfer);
    }
    env.storage().instance().remove(&PENDING_OP_KEY);
    env.storage().instance().remove(&PENDING_OP_TS_KEY);
    env.events().publish(
        (
            EVENT_OP_CAN,
            crate::event_schema::event_version(EVENT_OP_CAN),
            caller.clone(),
        ),
        (),
    );
    Ok(())
}

/// Returns the pending operator address, if any.
pub fn get_pending_operator(env: &Env) -> Result<Option<Address>, SLAError> {
    crate::SLACalculatorContract::check_version(env)?;
    Ok(env.storage().instance().get(&PENDING_OP_KEY))
}

/// Permanently renounces admin authority. Irreversible.
pub fn renounce_admin(env: &Env, caller: &Address) -> Result<(), SLAError> {
    crate::SLACalculatorContract::check_version(env)?;
    crate::config_freeze::require_not_frozen(env)?;
    crate::SLACalculatorContract::require_admin(env, caller)?;
    env.storage().instance().set(&crate::ADMIN_RENOUNCED_KEY, &true);
    env.storage().instance().remove(&ADMIN_KEY);
    env.storage().instance().remove(&PENDING_ADMIN_KEY);
    env.storage().instance().remove(&PENDING_ADMIN_TS_KEY);
    if env.storage().instance().has(&PENDING_OP_KEY) {
        // Renounce must invalidate every pending governance proposal: an
        // adminless contract must not allow a stale operator handoff to fire.
        env.storage().instance().remove(&PENDING_OP_KEY);
        env.storage().instance().remove(&PENDING_OP_TS_KEY);
        env.events().publish(
            (
                EVENT_OP_CAN,
                crate::event_schema::event_version(EVENT_OP_CAN),
                caller.clone(),
            ),
            (),
        );
    }
    env.events().publish(
        (
            EVENT_ADMIN_REN,
            crate::event_schema::event_version(EVENT_ADMIN_REN),
            caller.clone(),
        ),
        (),
    );
    Ok(())
}

/// Replaces the operator address directly (single-step, admin only).
///
/// # Single-step operator assignment (legacy break-glass path)
///
/// This function replaces the operator **immediately** without requiring the
/// new operator's consent. It is a legacy path retained from the #28 era,
/// before the two-step `propose_operator`/`accept_operator` handoff (#64)
/// was introduced.
///
/// ## Consent semantics
///
/// Unlike the two-step path (`op_prop` → `op_acc`), this function does **not**
/// call `require_auth()` on the new operator address. The new operator never
/// explicitly consents to the role change. The admin's authorization is the
/// only consent required.
///
/// ## Event trail
///
/// Emits a single `op_set` event carrying `(new_operator,)` in the payload.
/// This differs from the two-step path which emits `op_prop` on proposal and
/// `op_acc` on acceptance. Backend consumers can distinguish the two paths by
/// the event name: `op_set` = non-consented direct set, `op_prop`+`op_acc` =
/// consented handoff.
///
/// ## Intended use
///
/// Use `set_operator` as a **break-glass** mechanism when the two-step flow is
/// impractical (e.g., the current operator's key is compromised and the new
/// operator cannot be reached for `accept_operator`). For routine operator
/// rotations, prefer the two-step path.
///
/// ## Pending-slot interaction
///
/// A direct assignment **cancels** any pending operator proposal: if
/// `PENDING_OP_KEY` holds a proposal, `set_operator` clears it (and its
/// timestamp) before installing the new operator and emits an `op_can`
/// event so indexers can observe the cancellation. This guarantees a stale
/// handoff can never override the admin's single-step decision and that the
/// pending slot is left empty for the next two-step attempt. (#569)
///
/// Pending *admin* proposals are unaffected.
///
/// ## Gating
///
/// - Requires admin role (`require_admin`).
/// - Blocked when config is frozen (`require_not_frozen`).
/// - Requires storage version match (`check_version`).
pub fn set_operator(env: &Env, caller: &Address, new_operator: &Address) -> Result<(), SLAError> {
    crate::SLACalculatorContract::check_version(env)?;
    crate::config_freeze::require_not_frozen(env)?;
    crate::SLACalculatorContract::require_admin(env, caller)?;
    if env.storage().instance().has(&PENDING_OP_KEY) {
        // A direct assignment invalidates any pending operator proposal so a
        // stale handoff can never override the admin's single-step decision.
        env.storage().instance().remove(&PENDING_OP_KEY);
        env.storage().instance().remove(&PENDING_OP_TS_KEY);
        env.events().publish(
            (
                EVENT_OP_CAN,
                crate::event_schema::event_version(EVENT_OP_CAN),
                caller.clone(),
            ),
            (),
        );
    }
    env.storage().instance().set(&OPERATOR_KEY, new_operator);
    env.events().publish(
        (
            EVENT_OP_SET,
            crate::event_schema::event_version(EVENT_OP_SET),
            caller.clone(),
        ),
        (new_operator.clone(),),
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::{SLACalculatorContract, SLACalculatorContractClient, SLAError};
    use soroban_sdk::{testutils::{Address as _, Ledger as _}, Address, Env};

    fn setup() -> (Env, SLACalculatorContractClient<'static>, Address, Address) {
        let env = Env::default();
        env.mock_all_auths();
        let id = env.register_contract(None, SLACalculatorContract);
        let client = SLACalculatorContractClient::new(&env, &id);
        let admin = Address::generate(&env);
        let operator = Address::generate(&env);
        client.initialize(&admin, &operator);
        (env, client, admin, operator)
    }

    #[test]
    fn test_propose_and_accept_admin_handoff() {
        let (env, client, admin, _op) = setup();
        let new_admin = Address::generate(&env);
        client.propose_admin(&admin, &new_admin);
        assert_eq!(client.get_pending_admin(), Some(new_admin.clone()));
        client.accept_admin(&new_admin);
        assert_eq!(client.get_admin(), new_admin);
        assert_eq!(client.get_pending_admin(), None);
    }

    #[test]
    fn test_cancel_admin_proposal_clears_pending() {
        let (env, client, admin, _op) = setup();
        let new_admin = Address::generate(&env);
        client.propose_admin(&admin, &new_admin);
        client.cancel_admin_proposal(&admin);
        assert_eq!(client.get_pending_admin(), None);
    }

    #[test]
    fn test_expired_admin_proposal_fails_with_typed_error() {
        let (env, client, admin, _op) = setup();
        let new_admin = Address::generate(&env);
        client.propose_admin(&admin, &new_admin);
        env.ledger().with_mut(|l| { l.timestamp = l.timestamp + super::PROPOSAL_EXPIRY_WINDOW + 1; });
        let res = client.try_accept_admin(&new_admin);
        assert_eq!(res, Err(Ok(SLAError::ProposalExpired)));
    }

    #[test]
    fn test_unauthorized_operator_claim_rejected() {
        let (env, client, admin, _op) = setup();
        let pending = Address::generate(&env);
        let stranger = Address::generate(&env);
        client.propose_operator(&admin, &pending);
        let res = client.try_accept_operator(&stranger);
        assert_eq!(res, Err(Ok(SLAError::Unauthorized)));
    }

    #[test]
    fn test_set_operator_cancels_pending_operator_proposal() {
        let (env, client, admin, _op) = setup();
        let pending = Address::generate(&env);
        let direct = Address::generate(&env);
        client.propose_operator(&admin, &pending);
        assert!(client.get_pending_operator().is_some());
        client.set_operator(&admin, &direct);
        assert_eq!(client.get_operator(), direct);
        assert_eq!(client.get_pending_operator(), None);
    }
}

