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