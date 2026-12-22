//! Event publication module.
//!
//! This module is reserved for event publication helpers. All event schemas
//! and topic layouts are defined in [`event_schema.rs`](event_schema), which is
//! the canonical source of truth for event structure.
//!
//! # Topic Layout Convention
//!
//! All events follow the 3-topic layout defined in [`event_schema.rs`](event_schema):
//! - topic[0] = event name (Symbol constant)
//! - topic[1] = event version ("v1")
//! - topic[2] = event-specific context (severity, caller address, etc.)
//!
//! Event publication should use direct `env.events().publish()` calls with
//! the topic tuple `(EVENT_NAME, EVENT_VERSION, context)` to ensure consistency.
//!
//! # Ordering Guarantees
//!
//! The guarantees below are implemented by the contract and exercised by
//! [`event_ordering_tests.rs`](event_ordering_tests):
//!
//! - **Configuration before dependent work**: a `cfg_upd` event is always
//!   emitted before any dependent `sla_calc` or `set_int` event that relies on
//!   the updated configuration.
//! - **Call order within a transaction**: `sla_calc` and `set_int` events are
//!   emitted in the order the corresponding contract calls are made.
//! - **Pause before unpause**: a `paused` event precedes the matching `unpause`
//!   event for the same lifecycle transition.
//! - **Stats before decisions**: a `stats_sat` event precedes the decision
//!   events (`sla_calc`, `set_int`, etc.) produced for the same calculation.
//! - **Lifecycle order**: admin and operator lifecycle events are emitted in
//!   the order the lifecycle transitions occur.
//!
//! ## Non-Guarantees
//!
//! Consumers must not rely on the following, which are explicitly **not**
//! guaranteed:
//!
//! - **No cross-contract interleaving guarantees**: ordering is only defined
//!   for events emitted by this contract; events from other contracts in the
//!   same ledger are not ordered relative to these.
//! - **No adjacency assumption**: `sla_calc` and `set_int` are not guaranteed
//!   to be adjacent in the event stream; other events may appear between them.
//! - **Failed calls emit no events**: a contract call that traps or fails
//!   produces no events, so consumers must not infer a failed call from a
//!   missing event.
//!
//! See `docs/event-ordering-guarantees.md` for the full specification and
//! rationale behind these guarantees.
//!
//! # Consumer Replay Guidance
//!
//! Events are deterministic and replayable per ledger: replaying the ledger
//! stream in order reproduces the same event sequence. Consumers should:
//!
//! 1. **Pin event versions per name** using
//!    [`event_schema::event_version`](event_schema::event_version) so that
//!    schema evolution is handled explicitly. See
//!    `docs/EVENT_COMPATIBILITY_POLICY.md` for the compatibility policy.
//! 2. **Process events in ledger order**, never reordering or deduplicating
//!    across ledgers.
//! 3. **Correlate by identity, not position**: use `outage_id` together with
//!    the ledger-bound `correlation_id` from
//!    [`event_correlation.rs`](event_correlation) to associate related events.
//!    Do not rely on positional adjacency between events (for example, between
//!    `sla_calc` and `set_int`).
//!
//! ## Example Commands
//!
//! Run the ordering test suite:
//!
//! ```text
//! cargo test -p apexchainx_calculator event_ordering_tests
//! ```
//!
//! Run the library-level ordering tests:
//!
//! ```text
//! cargo test -p apexchainx_calculator --lib event_ordering
//! ```
//!
//! # Related Modules and Docs
//!
//! - [`event_schema.rs`](event_schema) — canonical event schemas, topic
//!   layout, and [`event_version`](event_schema::event_version).
//! - [`event_correlation.rs`](event_correlation) — ledger-bound
//!   `correlation_id` helpers for correlating related events.
//! - [`event_ordering_tests.rs`](event_ordering_tests) — tests covering the
//!   ordering guarantees above.
//! - `docs/event-ordering-guarantees.md` — ordering guarantees and
//!   non-guarantees.
//! - `docs/EVENT_COMPATIBILITY_POLICY.md` — event versioning and
//!   compatibility policy.
//! # Payload-size guardrails (#1174)
//!
//! Soroban does not publish a fixed "maximum event fields" constant; event
//! cost is charged through the host budget and the serialized XDR size. The
//! constants below are therefore a **conservative internal convention**, not
//! a protocol limit: they pin the widest payload the contract emits today and
//! make accidental growth fail a unit test before it reaches the ledger.
//!
//! The widest data payload is the settlement intent (10 fields), followed by
//! the SLA calculation event (9). Together with the 3 topics, the worst case
//! is [`worst_case_value_count`] host values for one event.

/// Number of topics in every ApexChainx event.
pub const MAX_EVENT_TOPICS: usize = 3;

/// Longest `symbol_short!` topic name in the contract (9 characters).
pub const MAX_TOPIC_SYMBOL_LEN: usize = 9;

/// Widest data payload currently published: `settle_int` (settlement intent).
pub const SETTLEMENT_INTENT_DATA_FIELDS: usize = 10;

/// Data payload published with `sla_calc`.
pub const SLA_CALC_DATA_FIELDS: usize = 9;

/// Data payload published with `stats_sat`.
pub const STATS_SAT_DATA_FIELDS: usize = 3;

/// Guardrail applied to every event payload.
pub const MAX_EVENT_DATA_FIELDS: usize = SETTLEMENT_INTENT_DATA_FIELDS;

/// Why an event shape was rejected by [`check_event_shape`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EventShapeError {
    /// More than [`MAX_EVENT_TOPICS`] topics.
    TooManyTopics,
    /// More than [`MAX_EVENT_DATA_FIELDS`] data fields.
    TooManyDataFields,
    /// A symbol topic is longer than [`MAX_TOPIC_SYMBOL_LEN`] characters.
    TopicSymbolTooLong,
}

/// Checks an event's shape against the payload-size guardrails.
///
/// `topic_symbol_lengths` contains the character length of each symbol topic
/// (the data payload is not inspected here). The function is pure so tests and
/// future publication helpers can use it without a Soroban `Env`.
#[must_use]
pub fn check_event_shape(
    topic_count: usize,
    data_field_count: usize,
    topic_symbol_lengths: &[usize],
) -> Result<(), EventShapeError> {
    if topic_count > MAX_EVENT_TOPICS {
        return Err(EventShapeError::TooManyTopics);
    }
    if data_field_count > MAX_EVENT_DATA_FIELDS {
        return Err(EventShapeError::TooManyDataFields);
    }
    if topic_symbol_lengths
        .iter()
        .any(|&length| length > MAX_TOPIC_SYMBOL_LEN)
    {
        return Err(EventShapeError::TopicSymbolTooLong);
    }
    Ok(())
}

/// Worst-case number of host values (topics + data fields) in one event.
#[must_use]
pub const fn worst_case_value_count() -> usize {
    MAX_EVENT_TOPICS + MAX_EVENT_DATA_FIELDS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_current_events_stay_within_guardrails() {
        // topic lengths: name, version ("v1"), context
        assert_eq!(check_event_shape(3, SLA_CALC_DATA_FIELDS, &[8, 2, 6]), Ok(()));
        assert_eq!(
            check_event_shape(3, SETTLEMENT_INTENT_DATA_FIELDS, &[6, 2, 7]),
            Ok(())
        );
        assert_eq!(check_event_shape(3, STATS_SAT_DATA_FIELDS, &[9, 2, 7]), Ok(()));
    }

    #[test]
    fn test_oversized_shapes_are_rejected() {
        assert_eq!(
            check_event_shape(4, 1, &[6, 2, 7]),
            Err(EventShapeError::TooManyTopics)
        );
        assert_eq!(
            check_event_shape(3, MAX_EVENT_DATA_FIELDS + 1, &[6, 2, 7]),
            Err(EventShapeError::TooManyDataFields)
        );
        assert_eq!(
            check_event_shape(3, 1, &[MAX_TOPIC_SYMBOL_LEN + 1]),
            Err(EventShapeError::TopicSymbolTooLong)
        );
    }

    #[test]
    fn test_worst_case_value_count_is_topics_plus_widest_payload() {
        assert_eq!(worst_case_value_count(), 13);
        assert_eq!(MAX_EVENT_DATA_FIELDS, SETTLEMENT_INTENT_DATA_FIELDS);
    }
}
