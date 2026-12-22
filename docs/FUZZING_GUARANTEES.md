# Fuzzing Guarantees

> **Status:** Active
> **Audience:** Contract contributors, reviewers, and auditors
> **Last updated:** 2026-08-29

## Table of Contents

- [Overview](#overview)
- [What the fuzz suite guarantees](#what-the-fuzz-suite-guarantees)
- [What the fuzz suite does not guarantee](#what-the-fuzz-suite-does-not-guarantee)
- [Where the spec lives](#where-the-spec-lives)
- [Which statement is authoritative](#which-statement-is-authoritative)
- [Running the suite](#running-the-suite)
- [Local fuzz target commands](#local-fuzz-target-commands)
- [Adding or changing a target](#adding-or-changing-a-target)

## Overview

The contract has two distinct fuzzing layers, and it is worth being precise
about which is which:

| Layer | Where | Runs on | Toolchain |
|---|---|---|---|
| **Property tests** | `apexchainx_calculator/src/fuzz_tests.rs` | Every commit (`just fuzz`, `just ci`) | Stable, `proptest` |
| **Coverage-guided fuzzing** | `apexchainx_calculator/fuzz/fuzz_targets/` | Nightly (`.github/workflows/fuzz.yml`) | Nightly, `cargo-fuzz` + libFuzzer |

`just fuzz` runs the *first* one. The cargo-fuzz targets are a separate crate
with a separate workspace and are not built by `cargo test`, `cargo clippy`, or
`just ci`.

### The problem this document exists to prevent

The cargo-fuzz targets were originally written in the standard first form: run
the function, assert nothing, let libFuzzer watch for a crash. On functions
whose arithmetic is already guarded by `checked_mul` / `checked_neg` — which is
all of them here — that finds essentially nothing. Worse, a semantic regression
is invisible to it: if `compute_result` started treating `mttr == threshold` as
a violation, no input would crash, the nightly job would stay green, and the
only thing standing between that and a release would be the finite set of
golden vectors in `parity_tests`.

The targets now assert the documented semantics on every input. The rest of this
document says exactly what that buys.

## What the fuzz suite guarantees

Each target's own header lists its invariants; this is the summary.

### `compute_result`

Every input is checked against `spec::expected_compute_result`, an independent
restatement of the documented rules:

- **The met/violated boundary.** `mttr == threshold` is *met*. Only
  `mttr > threshold` is a violation.
- **Reward tiers.** The performance ratio `(mttr * 100) / threshold` selects
  `top` / `excel` / `good` at exactly 50 and 75, with 200% / 150% / 100%
  multipliers.
- **Overflow handling.** An overflowing penalty or reward returns exactly
  `InvalidPenaltyAmount` / `InvalidRewardAmount` — never a saturated amount and
  never a different code. Because the target no longer filters its inputs
  through `validate_config`, these paths are actually reached.
- **Sign discipline.** A stored reward is strictly positive, a stored penalty
  strictly negative. A settlement can never be a no-op.
- **Input pass-through and determinism.** `outage_id`, `mttr_minutes`,
  `threshold_minutes`, `config_version_hash` and `recorded_at` come back
  unchanged, and two identical calls agree.
- **Agreement between the contract's two copies of the rule.**
  `SLACalculatorContract::compute_result` (the on-chain path used by
  `calculate_sla`, `calculate_sla_view` and `replay_calculate_sla`) and
  `calculation::compute_result` (the copy the parity baseline checks) are
  asserted equal, so a fix applied to one and missed on the other is a failure
  rather than a silent divergence between production and its own release gate.

### `validate_config`

Every input is checked against `spec::expected_validate_config`:

- **It accepts exactly the documented set** — not a superset, not a subset.
- **It returns the documented error, not merely an error.** The precedence
  (severity → threshold → penalty → reward → severity-specific →
  cross-parameter) is therefore a tested property, and the error code stays a
  deterministic function of the inputs that backends can branch on.
- **Severity-specific bounds** for all four canonical severities.
- **Cross-parameter consistency**: `penalty * 3 < reward * 2`.
- **Non-canonical severities are always rejected** with `InvalidSeverity`.
- **Validation is sufficient, not merely necessary.** Anything it accepts is run
  through `compute_result` for several MTTRs including `u32::MAX`, and must
  produce a usable settlement. This is the cross-check that ties the two
  documented surfaces together.

### `config_mutation_sequences`

Stateful. Generates sequences of `set_config`, `set_custom_severity`,
`remove_custom_severity`, `set_retention_limit` and `calculate_sla` and asserts
that no sequence leaves the contract inconsistent: canonical snapshot shape and
ordering, cross-severity penalty ordering, retention bounds, custom severities
never shadowing canonical names, and history staying bounded and well-formed.

### `governance_sequences`

Stateful. Generates admin and operator role-transfer sequences, including
proposal, acceptance, cancellation, direct operator updates, renunciation, and
ledger-time advancement. The harness tracks the active admin and operator
after every successful handoff and checks that each still matches contract
storage after every operation. Advancing time past the 90-day expiry window
must reject each pending proposal without changing the active role or clearing
the pending slot. Boundary behavior at exactly 90 days and 90 days plus one
second is also pinned by the governance unit tests.

## What the fuzz suite does not guarantee

Stating the gaps is as important as stating the coverage.

- **External authorization signatures are mocked in the stateful target.**
  Governance role transitions and role-state consistency are fuzzed by
  `governance_sequences`; caller-role rejection and other authorization
  boundaries are covered by `auth_matrix_tests` and `governance_tests.rs`.
  Pause/unpause and config-freeze access boundaries are covered by the auth
  matrix as well.
- **Event payloads are not asserted by the pure targets.** `compute_result` and
  `validate_config` emit nothing. Event shape and topic stability are covered by
  `event_schema.rs`, `topic_stability_tests.rs` and `event_ordering_tests.rs`.
- **Duplicate detection and replay are not fuzzed directly.** The
  `DuplicateOutageInput` / `OutageRecalcLimit` decision table is unit-tested;
  `config_mutation_sequences` exercises it only incidentally.
- **Storage cost and footprint are out of scope.** See
  `storage_footprint_tests.rs` and `docs/STORAGE_FOOTPRINT_POLICY.md`.
- **Cross-contract behaviour is covered by unit and property tests, not the pure fuzz targets.** `cross_contract_safety.rs` checks call status and depth boundaries; `fuzz_tests.rs` generates call/finalize/rollback sequences and asserts guard depth, remaining capacity, and pending-state invariants after every step.
- **The pure targets do not construct an `Env`.** They exercise pure functions
  only; nothing about storage, ledger state or the budget is asserted by them.
- **Fuzzing proves absence of counterexamples found, not absence of bugs.** A
  green nightly run means libFuzzer did not find an input that violates the
  asserted invariants within its budget. Invariants nobody wrote down are not
  checked.

## Where the spec lives

The durable problem with assertion-heavy fuzzing is that encoding the spec in
the target duplicates it — the same drift the assertions are meant to catch.
This repository resolves it as follows:

```
apexchainx_calculator/src/spec.rs        ← the executable spec (no_std, dependency-free)
apexchainx_calculator/src/fuzz_spec.rs   ← assertion bodies comparing impl to spec
apexchainx_calculator/fuzz/fuzz_targets/ ← input decoding only, a few lines each
```

- **`spec.rs`** is an independent restatement of the documented rules. It
  deliberately does *not* call the contract; `impl == spec` is only meaningful
  when the two sides are written separately. Making any function there delegate
  to the implementation would silently void every test and target built on it.
- **`fuzz_spec.rs`** holds every assertion the targets make. It lives in the
  library, so `cargo test --lib` type-checks it on every commit and its unit
  tests exercise it on fixed boundary vectors. This matters more than it may
  look: the fuzz crate needs nightly, `cargo-fuzz` and a C++ toolchain for
  `libfuzzer-sys`, so assertion logic written inside a target is invisible to
  every routine check and can rot — or fail to compile — unnoticed. It also
  settles how a target reaches contract internals: `compute_result` is private
  and `validate_config` is `pub(crate)`, both inside the `#[contractimpl]`
  block, so widening them to `pub` would add them to the deployed ABI. A
  descendant module can call them without changing a single exported symbol.
- **The targets** decode fuzzer bytes and call into `fuzz_spec`. Keeping them
  thin is what keeps the spec in one place.

The practical consequence: **the fuzz suite's contract is enforced by
`just test`.** The nightly campaign adds coverage-guided input search on top of
assertions that are already being compiled and exercised on every commit.

## Which statement is authoritative

Assertion-heavy fuzzing finds two kinds of failure, and they need different
responses. When a target reports `impl != spec`, exactly one of three things is
true, and they are resolved in this order:

1. **The implementation regressed.** Fix the implementation. This is the outcome
   the targets exist to produce.
2. **The spec restatement is wrong** — a transcription slip in `spec.rs`. Fix
   `spec.rs`. Nothing else changes.
3. **The behaviour changed deliberately** and the documented rule is now stale.
   Then, and only then, update `spec.rs` — *and* the prose docs it cites, *and*
   `test_snapshots/tests/parity_baseline.json` plus the inline table in
   `parity_tests.rs` — in the same commit, and record it in `CHANGELOG.md`.

Case 3 is a reviewed, deliberate break. **It is never correct to edit `spec.rs`
solely to turn a red build green.** If you cannot say which of the three cases
applies, the answer is not case 3.

The same ordering resolves code-versus-prose conflicts elsewhere: the contract
implementation is the canonical source of truth, and a document that disagrees
with it is a document to be corrected (this is already the stated policy in
`docs/HISTORY_PAGINATION_POLICY.md` § Canonical source of truth).

## Running the suite

```sh
just fuzz          # proptest property tests — stable toolchain, seconds
just test          # includes the fuzz_spec unit tests that pin the invariants
just fuzz-build    # compile the cargo-fuzz targets (nightly + cargo-fuzz)
just fuzz-run compute_result 60   # one coverage-guided campaign, 60s
```

`just fuzz-build` is the cheap check worth running after touching anything in
`fuzz/`, `spec.rs` or `fuzz_spec.rs`: it catches a target that no longer
compiles without waiting for the nightly job.

## Local fuzz target commands

Each target under `apexchainx_calculator/fuzz/fuzz_targets/` can be run locally
with `cargo-fuzz`. Run the commands from `apexchainx_calculator/` so the fuzz
crate's own `Cargo.toml` is picked up. All invocations below are deterministic
in the sense that they use the checked-in seed corpus, a fixed `-max_len`, and
an explicit `-runs` budget rather than an open-ended wall-clock campaign; the
same command against the same corpus performs the same number of executions.

```sh
cd apexchainx_calculator
cargo +nightly fuzz run <target> corpus/<target> -- -max_len=<N> -runs=<R>
```

- **Seed corpus.** `fuzz/corpus/<target>/` holds the checked-in seeds. The
  first argument after the target name is the corpus directory; libFuzzer reads
  it, and any new inputs it discovers are written back there. Commit new seeds
  only when they are small and reproducible — they are part of the deterministic
  baseline.
- **Artifacts.** Crashes and timeouts land in `fuzz/artifacts/<target>/`. A
  non-empty artifacts directory is a failure; reproduce it with
  `cargo +nightly fuzz run <target> fuzz/artifacts/<target>/<file>`.
- **Runtime guidance.** The `-runs` budgets below are sized so a full pass
  finishes in seconds on a laptop. They are guidance, not a CI contract — the
  nightly workflow in `.github/workflows/fuzz.yml` sets its own budget and is
  not affected by these commands.

| Target | What it drives | Example invocation | Expected runtime |
|---|---|---|---|
| `calculator` | End-to-end calculator entry points (`calculate_sla`, `calculate_sla_view`, `replay_calculate_sla`) | `cargo +nightly fuzz run calculator corpus/calculator -- -max_len=256 -runs=20000` | ~5–15 s |
| `compute_result` | Pure `compute_result` against `spec::expected_compute_result` | `cargo +nightly fuzz run compute_result corpus/compute_result -- -max_len=128 -runs=50000` | ~5–10 s |
| `validate_config` | Pure `validate_config` against `spec::expected_validate_config` | `cargo +nightly fuzz run validate_config corpus/validate_config -- -max_len=128 -runs=50000` | ~5–10 s |
| `config_mutation_sequences` | Stateful config mutation sequences | `cargo +nightly fuzz run config_mutation_sequences corpus/config_mutation_sequences -- -max_len=512 -runs=5000` | ~15–30 s |
| `governance` | Governance entry points and role checks | `cargo +nightly fuzz run governance corpus/governance -- -max_len=256 -runs=10000` | ~10–20 s |
| `governance_sequences` | Stateful admin/operator handoff sequences | `cargo +nightly fuzz run governance_sequences corpus/governance_sequences -- -max_len=512 -runs=5000` | ~15–30 s |
| `history_state_machine` | Stateful history/retention state machine | `cargo +nightly fuzz run history_state_machine corpus/history_state_machine -- -max_len=512 -runs=5000` | ~15–30 s |

Notes:

- The stateful targets (`config_mutation_sequences`, `governance_sequences`,
  `history_state_machine`) decode longer byte strings into operation sequences,
  so their `-max_len` is larger and their `-runs` budget smaller; expect them to
  dominate local runtime.
- If a target has no checked-in corpus directory yet, create it
  (`mkdir -p fuzz/corpus/<target>`) — libFuzzer starts from an empty corpus and
  still runs deterministically for a fixed `-runs` budget.
- To reproduce a single input without fuzzing, pass the file directly:
  `cargo +nightly fuzz run <target> fuzz/artifacts/<target>/<file>`.

## Adding or changing a target

1. Write the invariant as an assertion body in `fuzz_spec.rs`, with a doc
   comment listing what it asserts *beyond panic-freedom* and why each item
   matters.
2. Add a unit test in `fuzz_spec.rs` that exercises it on the boundary vectors —
   this is what keeps it working on the stable toolchain.
3. Keep the target itself to input decoding plus a call.
4. Give the target a header covering: what it asserts, what it does not, and a
   pointer back here for the authority policy.
5. Add the target to the matrix in `.github/workflows/fuzz.yml`, to
   `fuzz/Cargo.toml`, and to the table in
   [Local fuzz target commands](#local-fuzz-target-commands).
6. Verify the assertion actually bites — break the implementation on purpose,
   confirm the unit tests fail, then revert. An assertion that cannot fail is
   worse than none, because it reads as coverage.
