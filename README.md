<p align="center">
  <img src="https://img.shields.io/badge/status-active-success.svg" alt="Status: Active">
  <img src="https://img.shields.io/badge/license-MIT-blue.svg" alt="License: MIT">
  <img src="https://img.shields.io/badge/version-0.1.0-blueviolet" alt="Version: 0.1.0">
  <img src="https://img.shields.io/badge/Soroban_SDK-21.0.0-important" alt="Soroban SDK: 21.0.0">
  <img src="https://img.shields.io/badge/rustc-stable-success" alt="Rust: stable">
  <img src="https://img.shields.io/badge/platform-Stellar_Network-000" alt="Platform: Stellar Network">
  <a href="https://codecov.io/gh/ApexChainx/ApexChainx-Contracts"><img src="https://codecov.io/gh/ApexChainx/ApexChainx-Contracts/branch/main/graph/badge.svg" alt="Coverage"></a>
</p>

# ApexChainx Smart Contracts

## Frequently Asked Questions

### What is ApexChainx?

ApexChainx is a smart contract platform built on the Stellar network for
deterministic SLA (Service Level Agreement) calculation, payment escrow,
and multi-party settlement.

### What blockchain does this use?

These contracts run on the **Stellar network** using the **Soroban** smart
contract platform.

### How is SLA calculated?

The contract takes severity level, measured MTTR (Mean Time To Repair), and
configured thresholds to determine whether SLA targets were met. Results include
status (met/violated), payment type (reward/penalty), and rating.

### Can I call contracts directly from the frontend?

**No.** All contract invocations must go through the backend API layer. The
frontend never interacts with contracts directly.

### How are contract upgrades handled?

The contract includes a version negotiation protocol (`get_version_info()`) that
allows backends to verify compatibility before deployment. Full upgrade procedures
— including preflight checks, migration execution, post-upgrade verification, and
rollback — are documented in the **[Upgrade Playbook](docs/UPGRADE_PLAYBOOK.md)**.

### How does severity telemetry reset and reinitialize?

Telemetry counters (`get_severity_telemetry()`) track per-severity calculation counts, violation counts, and violation rates over a 7-day rolling window:
- **Lazy On-Invocation Reset**: Reset logic is lazily evaluated during `calculate_sla` calls. If $\ge 7$ days (604,800 seconds) have elapsed since the last calculation or violation timestamp for a severity lane, that lane's calculation and violation counters are cleared to 0 before recording the current operation.
- **Per-Lane Isolation**: Telemetry resets independently per severity lane (`critical`, `high`, `medium`, `low`). Infrequent calculations in one lane do not cause resets in active lanes.
- **Impact on Dashboards & Consumers**: Querying `get_severity_telemetry()` directly reads the currently stored state. If a lane has been inactive for $\ge 7$ days, dashboards will show pre-reset cumulative counters until the next `calculate_sla` execution in that lane triggers the lazy reset. Backend consumers tracking historical trendlines should combine on-chain telemetry with event streams (`EVENT_SLA_CALC`) or store periodic snapshots.

### What stops an operator from spamming the same outage ID?

`calculate_sla` is idempotent: resubmitting an outage with an unchanged config
hash and identical inputs returns the stored result and writes nothing — no
history entry, no statistics, no telemetry, no events — so retries are safe and
cannot skew reported violation rates. Resubmitting the *same* outage with
different inputs is rejected (`DuplicateOutageInput`), and a config change opens
a new stored generation for that outage, capped at 16 retained entries
(`OutageRecalcLimit`) so one outage cannot crowd others out of the retention
window. Admin pruning frees that headroom again.

### Can I add custom severity levels beyond critical/high/medium/low?

**Yes.** The admin can register arbitrary severity names via
`set_custom_severity()` (admin-only). Custom severities are stored in a
separate `CUSTOM_CONFIG_KEY` map and validated against the same general bounds
(1–1440 min threshold, 1–10000 penalty, 1–100000 reward, and
`penalty × 1.5 < reward`). They work identically in `calculate_sla` and
`calculate_sla_view`, but are excluded from the canonical config version hash
and snapshot. Use `get_custom_config_snapshot()` to inspect them and
`remove_custom_severity()` to unregister. See
[docs/config-validation.md](docs/config-validation.md#custom-severity-configuration-setcustomseverity)
for budget estimates and compatibility details.

### Is the contract upgradeable?

No. The contract is not natively upgradeable. Upgrades require deploying a new
contract and migrating state through the backend.

> **Soroban-based SLA calculator and multi-contract coordination suite for the Stellar network.**

This repository is the execution-layer side of the 3-repo architecture.

## Documentation

**→ [Documentation Index](docs/INDEX.md)** — the single navigation entry point for
every doc in the repository. It classifies each file as a **current reference**,
a **design note**, **superseded**, or **archived**, and links each one to the
code-adjacent source of truth. Start there before reading any other doc.

## Contract API Archetypes

Every public entrypoint in `apexchainx_calculator` belongs to one of three
archetypes. Knowing which category a method falls into tells you immediately
whether a call can be made freely, requires operator credentials, or is gated
behind admin authority.

### Read-only (no auth required, no state written)

These functions can be called by anyone at any time — including while the
contract is paused — and never modify on-chain state or emit events.

| Group | Methods |
|-------|---------|
| Healthcheck & version | `healthcheck`, `get_version_info`, `get_migration_state` |
| Pause / freeze status | `is_paused`, `get_pause_info`, `is_config_frozen` |
| Config views | `get_config`, `get_config_snapshot`, `get_config_version_hash`, `list_configs`, `get_last_config_update`, `get_config_bundle` |
| Custom severity views | `get_custom_severity`, `get_custom_config_snapshot` |
| Stats & telemetry | `get_stats`, `get_economic_exposure`, `get_severity_telemetry` |
| History views | `get_history`, `get_history_page`, `get_history_page_with_meta`, `get_history_by_outage`, `get_latest_by_outage` |

`get_history_page` follows the documented [History Pagination
Policy](docs/HISTORY_PAGINATION_POLICY.md) (issue #263): offset-based,
oldest-first, empty-page end-of-history signalling, and saturating
`offset + limit` arithmetic so extreme `u32` values can never overflow into
a wrong slice. `get_history_page_with_meta` returns the same page plus
`total` and `has_more` metadata so consumers can page without a separate
`get_history` call.
| Role queries | `get_admin`, `get_operator`, `get_pending_admin`, `get_pending_operator` |
| Introspection | `get_result_schema`, `get_failure_schema`, `get_contract_metadata`, `get_full_audit_state` |
| Retention helpers | `get_retention_limit`, `get_config_count`, `get_storage_version` |
| View-mode calculation | `calculate_sla_view`, `replay_calculate_sla` |

### Mutating — operator role

These functions write state and emit events. Only the current **operator**
address may call them.

| Method | What it writes |
|--------|----------------|
| `calculate_sla` | Appends a result to history, updates cumulative stats and per-severity telemetry, emits `sla_calc` and `set_int` events. Idempotent on exact replay; rejects conflicting duplicates with a `dup_input` event carrying the stored result. |

### Privileged — admin role

These functions can only be called by the current **admin** address. They
control the contract's lifecycle, configuration, and role management. Several
of them are irreversible (e.g., `renounce_admin`) or have broad blast radius
(e.g., `prune_history`), so treat them accordingly.

| Group | Methods |
|-------|---------|
| Lifecycle | `initialize`, `migrate` |
| Config management | `set_config`, `set_custom_severity`, `remove_custom_severity`, `freeze_config`, `unfreeze_config` |
| Operational controls | `pause`, `unpause`, `set_retention_limit` |
| Admin transfer | `propose_admin`, `accept_admin`, `cancel_admin_proposal`, `renounce_admin` |
| Operator transfer | `set_operator` *(legacy direct)*, `propose_operator`, `accept_operator`, `cancel_operator_proposal` |
| History pruning | `prune_history`, `prune_history_by_age` |

> **Quick rule of thumb for contributors:** if the method name starts with
> `get_`, `is_`, `list_`, `healthcheck`, `calculate_sla_view`, or
> `replay_calculate_sla` it is read-only and safe to call freely. Everything
> else either requires the operator role (`calculate_sla`) or the admin role
> (everything remaining).

### Minimal End-to-End Invoke Examples

The commands below use the [Stellar CLI](https://developers.stellar.org/docs/tools/developer-tools/cli/stellar-cli)
against a deployed `apexchainx_calculator` contract. Replace the placeholder
values (`CONTRACT_ID`, `ADMIN`, `OPERATOR`, `SOURCE`) with your own. For a
fuller walkthrough — including config setup and custom severities — see
[examples/initialize-and-configure.md](examples/initialize-and-configure.md)
and the scripted invocations in `scripts/invoke-examples.ts`.

#### 1. Deploy and initialize (admin)

`initialize` is admin-gated and must be called exactly once. It stores the
admin and operator addresses and seeds the default severity configuration.

```bash
# Build the WASM artifact
cargo build --target wasm32-unknown-unknown --release

# Deploy the contract and capture its ID
CONTRACT_ID=$(stellar contract deploy \
  --wasm target/wasm32-unknown-unknown/release/apexchainx_calculator.wasm \
  --source "$SOURCE" \
  --network testnet)

# Initialize with admin and operator addresses
stellar contract invoke \
  --id "$CONTRACT_ID" \
  --source "$ADMIN" \
  --network testnet \
  -- initialize \
  --admin "$ADMIN" \
  --operator "$OPERATOR"
```

`initialize` returns `()` on success. Calling it a second time fails with
`AlreadyInitialized`.

#### 2. Calculate SLA (operator)

`calculate_sla` is operator-gated. It appends a result to history, updates
cumulative stats and per-severity telemetry, and emits `sla_calc` and
`set_int`
events. Replaying the exact same outage inputs is idempotent and writes
nothing.

```bash
stellar contract invoke \
  --id "$CONTRACT_ID" \
  --source "$OPERATOR" \
  --network testnet \
  -- calculate_sla \
  --outage_id "outage-2024-001" \
  --severity "high" \
  --mttr_minutes 45
```

The returned `SLAResult` has the shape:

```json
{
  "outage_id": "outage-2024-001",
  "severity": "high",
  "mttr_minutes": 45,
  "status": "met",
  "payment_type": "reward",
  "rating": 95
}
```

Exact field values depend on the configured thresholds for the severity lane;
see [docs/config-validation.md](docs/config-validation.md) for the bounds.

#### 3. Page through history (read-only)

`get_history_page` is read-only and can be called by anyone, including while
the contract is paused. It returns results oldest-first using saturating
`offset + limit` arithmetic — see the
[History Pagination Policy](docs/HISTORY_PAGINATION_POLICY.md) for the full
contract.

```bash
stellar contract invoke \
  --id "$CONTRACT_ID" \
  --source "$SOURCE" \
  --network testnet \
  -- get_history_page \
  --offset 0 \
  --limit 10
```

The returned page is a JSON array of `SLAResult` entries (empty when `offset`
is at or past the end of history):

```json
[
  {
    "outage_id": "outage-2024-001",
    "severity": "high",
    "mttr_minutes": 45,
    "status": "met",
    "payment_type": "reward",
    "rating": 95
  }
]
```

Use `get_history_page_with_meta` instead when you also need `total` and
`has_more` without a separate `get_history` call.

> For the complete list of entrypoints and their auth requirements, see the
> [Documentation Index](docs/INDEX.md) and the
> [Contract API Compatibility](docs/CONTRACT_API_COMPATIBILITY.md) notes.

## Related Repositories

| Repository | Description |
|------------|-------------|
| [apexchainx-fe](https://github.com/ApexChainx/apexchainx-fe) | Frontend application (React/TypeScript) |
| [apexchainx-be](https://github.com/ApexChainx/apexchainx-be) | Backend API and contract bridge |

## Contract API Discovery

The contract exposes a `get_public_api()` function that returns a typed descriptor
enumerating all public methods, their mutability, auth requirements, and emitted
events. Backend and frontend consumers can call this at startup to
programmatically discover the contract's surface area without hard-coding
method names.

## Development Setup

### Quick Start with Dev Container (#281)

A [dev container](.devcontainer/) is provided for GitHub Codespaces and VS Code:

```bash
# Open in Codespaces or VS Code — the devcontainer auto-configures:
# - Rust toolchain + wasm32-unknown-unknown target
# - just command runner
# - Node.js + npx for tooling scripts
```

See [`.devcontainer/README.md`](.devcontainer/README.md) for detailed instructions.

### Local Setup

```bash
# 1. Install rustup (if not already installed)
#    https://rustup.rs

# 2. Install just (if not already installed)
#    brew install just  |  cargo install just  |  https://just.systems

# 3. Bootstrap the dev environment:
#    - installs the pinned Rust 1.94.1 toolchain (rustfmt + clippy components)
#    - adds the wasm32-unknown-unknown cross-compilation target
#    - verifies cargo is on PATH
just bootstrap

# 4. Verify your setup by running the full local CI equivalent:
just ci

# Fast release-candidate validation (before opening a PR)
just release-replay
```

See [CONTRIBUTING.md](CONTRIBUTING.md) for detailed setup instructions and a
description of every `just` recipe.

## Versioning & Compatibility

- **[Compatibility Tracking Matrix](docs/COMPATIBILITY_TRACKING_MATRIX.md)** — Tracking matrix for event-schema drift, storage-version drift, and deployment compatibility across releases.
- **[Reserved Keys & Event Topics Policy](docs/RESERVED_KEYS_POLICY.md)** — Reserved key prefix conventions and event-topic namespace rules.
- **[Event Topic Compatibility](docs/EVENT_TOPIC_COMPATIBILITY.md)** — Event topic compatibility and versioning policies.
- **[Contract API Compatibility](docs/CONTRACT_API_COMPATIBILITY.md)** — API compatibility assertions for backend integration.

## Operations & Reliability

- **[Migration State Consumption Guide](docs/MIGRATION_STATE_CONSUMPTION.md)** — How `get_migration_state()` should be consumed by backend services and operator tooling for safe contract upgrades, monitoring, and deployment pipelines.
- **[SLAError Failure Taxonomy](docs/FAILURE_TAXONOMY.md)** — Formal failure taxonomy for every `SLAError` code, including categories, severity, consumer impact, and recovery strategies.

## Security & Supply Chain

- **[WASM Binary Reproducibility Policy](docs/WASM_REPRODUCIBILITY_POLICY.md)** — Build input recording, artifact checksum provenance, and one-step maintainer verification for release WASM binaries.
- **[Release Artifact Provenance Policy](docs/RELEASE_PROVENANCE_POLICY.md)** — Guidelines for WASM output checksums and snapshot check-ins.
- **[Release Summary Format](docs/RELEASE_SUMMARY_FORMAT.md)** — Structured ship-review note format for maintainer release triage. Generate one with `just release-summary` (or `just release-summary <version>`).
- **[Severity Alias Deprecation Policy](docs/SEVERITY_ALIAS_POLICY.md)** — Policy for handling severity alias renames while preserving historical results (#239).
- **Dependency auditing:** `cargo audit` runs on CI for every push
- **Dependency hygiene:** `cargo machete` and `cargo udeps` prevent unused dependency drift — see [Dependency Hygiene in CONTRIBUTING.md](CONTRIBUTING.md#-dependency-hygiene) for details.
- **WASM integrity:** Release artifacts include SHA-256 manifests
- **Reproducible builds:** Local builds can be verified against CI-generated manifests

### Test Vector Artifacts for Backend Parity
For a full map of this repo's snapshot/fixture directories, their lifecycle, and
update workflow, see [docs/test-fixtures-guide.md](docs/test-fixtures-guide.md).
## Contract Lifecycle

The contract's state machine has four orthogonal axes — initialized,
version-matched, paused, and config-frozen — that stack to determine which
operations are permitted.

→ **[docs/CONTRACT_LIFECYCLE.md](docs/CONTRACT_LIFECYCLE.md)** — Mermaid
state-transition diagrams for init, pause, migrate, config-freeze, admin
transfer, and operator handoff flows, plus the combined state matrix and
invariants table.
## Contribution Resources

- **[Contributing Guide](CONTRIBUTING.md)** — Development workflow, code style, PR checklist
- **[Module Ownership Map](docs/MODULE_OWNERSHIP.md)** — Who reviews what: module-to-owner mapping for the contract crate, docs, CI, and tooling
- **[API Stability Scorecard](docs/API_STABILITY_SCORECARD.md)** — Compatibility risk classification for all public entrypoints
