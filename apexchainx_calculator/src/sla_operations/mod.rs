//! SLA operations workspace — isolated additive namespace.
//!
//! This module is the root of the `sla_operations` workspace under the
//! `apexchainx_calculator` crate. Everything here is additive: it does not
//! modify core contract entrypoints, storage keys, event schemas, or any
//! stabilised modules.
//!
//! # Module layout
//!
//! ```text
//! sla_operations/
//! ├── mod.rs              — this file; re-exports workspace modules
//! ├── fixtures/
//! │   ├── mod.rs          — fixture sub-module root
//! │   ├── policy_snapshots.rs    — SLAConfigSnapshot test fixtures
//! │   └── report_expectations.rs — SLAResult expectation fixtures
//! ├── tests/
//! │   ├── mod.rs          — test sub-module root (cfg(test) gated)
//! │   ├── policy_snapshots_fixtures_tests.rs
//! │   └── report_expectations_fixtures_tests.rs
//! └── docs/
//!     ├── README.md       — workspace architecture and contribution guide
//!     └── testing.md      — testing strategy for workspace modules
//! ```
//!
//! # Contribution boundaries
//!
//! Contributors working in this workspace MUST:
//! - Stay within `apexchainx_calculator/src/sla_operations/**`.
//! - Keep all code `no_std`-compatible (no `std::` imports).
//! - Write deterministic logic (no randomness, no I/O).
//! - Register new sub-modules only within this `mod.rs`.
//!
//! Contributors MUST NOT:
//! - Alter core storage keys or their types.
//! - Change existing event topic layouts or payload schemas.
//! - Modify `lib.rs` beyond adding a `pub mod sla_operations;` declaration.
//!
//! # Overview
//!
//! The workspace is organised around three concerns:
//!
//! - **Primitives** — the SLA policy and result types (`SLAConfigSnapshot`,
//!   `SLAResult`, and their supporting records) that describe what an SLA
//!   promises and what was actually observed.
//! - **Validation** — pure, deterministic checks over aggregation records and
//!   reporting windows. Validation helpers never mutate state and never
//!   perform I/O, so they can be called from both on-chain and off-chain code.
//! - **Reporting** — helpers that turn validated records into report-ready
//!   values, plus the fixture modules used to exercise them in tests.
//!
//! # Submodules
//!
//! - [`fixtures`] — deterministic test fixtures for the workspace:
//!   - `fixtures::policy_snapshots` builds `SLAConfigSnapshot` values for
//!     policy-level tests.
//!   - `fixtures::report_expectations` builds `SLAResult` expectations used
//!     to assert reporting output.
//! - `tests` (gated behind `#[cfg(test)]`) — unit tests covering the fixture
//!   modules. These are compiled only for test builds and add no runtime
//!   surface.
//!
//! Validation helpers live alongside the primitives they check; see
//! `docs/validation.md` for the full list of invariants and their error
//! conditions.
//!
//! # Usage examples
//!
//! All examples below are `no_std`-compatible: they use only workspace types
//! and never touch `std`, randomness, or I/O.
//!
//! ## Constructing a default policy snapshot
//!
//! ```ignore
//! use apexchainx_calculator::sla_operations::fixtures::policy_snapshots;
//!
//! // Build a deterministic snapshot for a policy-level test.
//! let snapshot = policy_snapshots::default_snapshot();
//! assert!(snapshot.is_valid());
//! ```
//!
//! ## Validating aggregation records and windows
//!
//! ```ignore
//! use apexchainx_calculator::sla_operations::fixtures::policy_snapshots;
//! use apexchainx_calculator::sla_operations::fixtures::report_expectations;
//!
//! let snapshot = policy_snapshots::default_snapshot();
//! let records = report_expectations::sample_aggregation_records();
//!
//! // Validation is pure: it returns a result and never mutates inputs.
//! let outcome = snapshot.validate_aggregation_records(&records);
//! assert!(outcome.is_ok());
//!
//! // Reporting windows are validated with the same deterministic rules.
//! let window = report_expectations::sample_reporting_window();
//! assert!(snapshot.validate_reporting_window(&window).is_ok());
//! ```
//!
//! ## Reporting
//!
//! ```ignore
//! use apexchainx_calculator::sla_operations::fixtures::policy_snapshots;
//! use apexchainx_calculator::sla_operations::fixtures::report_expectations;
//!
//! let snapshot = policy_snapshots::default_snapshot();
//! let records = report_expectations::sample_aggregation_records();
//!
//! // Produce a report-ready result from validated records.
//! let result = snapshot.build_report(&records);
//! assert_eq!(result, report_expectations::expected_default_result());
//! ```
//!
//! # Related documentation
//!
//! - Workspace README: `apexchainx_calculator/src/sla_operations/README.md`
//! - Architecture and contribution guide:
//!   `apexchainx_calculator/src/sla_operations/docs/README.md`
//! - Validation invariants and error conditions:
//!   `apexchainx_calculator/src/sla_operations/docs/validation.md`
//! - Testing strategy: `apexchainx_calculator/src/sla_operations/docs/testing.md`

pub mod fixtures;

/// Shared validation helpers (#1175). Declaring the namespace here makes the
/// validation modules and their tests part of the compiled crate instead of
/// leaving them as files that rot silently.
pub mod validation;

#[cfg(test)]
pub mod tests;
