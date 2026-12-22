# Fuzzing Guide

This directory contains the `cargo-fuzz` harnesses for the `apexchainx_calculator` contract. The fuzzers exercise the contract's pure logic, configuration validation, governance flows, and history state machine to surface panics, invariant violations, and unexpected state transitions.

For the guarantees each fuzzer is expected to uphold, see [`docs/FUZZING_GUARANTEES.md`](../../docs/FUZZING_GUARANTEES.md). For how to triage failures, see [`docs/FUZZING_TRIAGE.md`](../../docs/FUZZING_TRIAGE.md). For tier-boundary scenarios covered by the harnesses, see [`docs/FUZZ_TIER_BOUNDARY_SCENARIOS.md`](../../docs/FUZZ_TIER_BOUNDARY_SCENARIOS.md). The fuzz specification that maps targets to invariants lives in [`apexchainx_calculator/src/fuzz_spec.rs`](../src/fuzz_spec.rs). General contribution guidelines are in [`CONTRIBUTING.md`](../../CONTRIBUTING.md).

## Quickstart

### Prerequisites

- A **nightly** Rust toolchain (`rustup toolchain install nightly`).
- **`cargo-fuzz`**: `cargo install cargo-fuzz`.
- A **C++ compiler** (required by libFuzzer's build; e.g. `clang`/`g++` on Linux, Xcode command line tools on macOS).

### Build and run

All commands below are run from `apexchainx_calculator/fuzz`:

```bash
# Build all fuzz targets
cargo +nightly fuzz build

# Run a specific target
cargo +nightly fuzz run calculator
```

If you use the repository's `just` recipes, the equivalent commands are:

```bash
just fuzz-build
just fuzz-run <target>
```

`just fuzz-run` accepts a target name (for example `just fuzz-run validate_config`). See the root `justfile` for the exact recipe definitions.

## Target selection

Each file in `fuzz_targets/` is a separate fuzz target. Choose the target that matches the surface you are changing or investigating:

| Target | File | What it exercises | When to choose it |
| --- | --- | --- | --- |
| `calculator` | `fuzz_targets/calculator.rs` | Core calculator arithmetic and result computation over arbitrary inputs. | You changed calculation logic, numeric handling, or result formatting. |
| `compute_result` | `fuzz_targets/compute_result.rs` | The `compute_result` entry point and its input/output contract. | You changed the result-computation API or its edge-case handling. |
| `config_mutation_sequences` | `fuzz_targets/config_mutation_sequences.rs` | Sequences of configuration mutations applied in order. | You changed config mutation semantics, ordering, or cumulative effects. |
| `governance` | `fuzz_targets/governance.rs` | Single governance operations (proposals, voting, execution paths). | You changed governance action handling or authorization checks. |
| `governance_sequences` | `fuzz_targets/governance_sequences.rs` | Multi-step governance sequences and state transitions. | You changed governance state machines, sequencing, or cross-step invariants. |
| `history_state_machine` | `fuzz_targets/history_state_machine.rs` | History recording and state-machine transitions. | You changed history tracking, state transitions, or replay behavior. |
| `validate_config` | `fuzz_targets/validate_config.rs` | Configuration validation rules and rejection paths. | You changed validation constraints, bounds, or error conditions. |

When in doubt, run the target whose name most closely matches the module you touched, then run the sequence-based targets (`config_mutation_sequences`, `governance_sequences`, `history_state_machine`) if your change affects state across multiple operations.

## Corpus and artifacts

- **Corpus:** `corpus/<target>/` holds seed inputs for each target (for example `corpus/calculator/`). Add interesting inputs here to improve coverage; they are picked up automatically on the next run.
- **Artifacts:** `artifacts/<target>/` holds inputs that triggered failures. When a fuzzer crashes, libFuzzer writes the offending input to `artifacts/<target>/`.

To add a seed, drop a file into the target's corpus directory:

```bash
cp my_seed_input corpus/calculator/
```

Corpus and artifact directories are typically git-ignored; check `.gitignore` before committing. Share minimal reproducers in issues or PRs rather than committing large corpora.

## Corpus and minimization workflow

Fuzzing can accumulate large, redundant corpora. Use the built-in minimization commands to keep them small and fast:

```bash
# Minimize the corpus for a target (removes redundant inputs)
cargo +nightly fuzz cmin <target>

# Minimize a single crashing input to the smallest reproducer
cargo +nightly fuzz tmin <target> <input>
```

For example:

```bash
cargo +nightly fuzz cmin calculator
cargo +nightly fuzz tmin validate_config artifacts/validate_config/crash-<hash>
```

### Reproducing a failure

To replay a specific input deterministically, run the target with `-runs=1` and the input file:

```bash
cargo +nightly fuzz run <target> -runs=1 <file>
```

For example:

```bash
cargo +nightly fuzz run calculator -runs=1 artifacts/calculator/crash-<hash>
```

A typical workflow is:

1. Reproduce the crash with `-runs=1`.
2. Minimize it with `cmin`/`tmin`.
3. Confirm the minimized input still reproduces with `-runs=1`.
4. Add the minimized input to `corpus/<target>/` as a regression seed (if appropriate) and file the issue following [`docs/FUZZING_TRIAGE.md`](../../docs/FUZZING_TRIAGE.md).

## Related documentation

- [`docs/FUZZING_GUARANTEES.md`](../../docs/FUZZING_GUARANTEES.md) — invariants and guarantees per target.
- [`docs/FUZZING_TRIAGE.md`](../../docs/FUZZING_TRIAGE.md) — triage process for fuzzing failures.
- [`docs/FUZZ_TIER_BOUNDARY_SCENARIOS.md`](../../docs/FUZZ_TIER_BOUNDARY_SCENARIOS.md) — tier-boundary scenarios exercised by the harnesses.
- [`apexchainx_calculator/src/fuzz_spec.rs`](../src/fuzz_spec.rs) — fuzz specification and target-to-invariant mapping.
- [`CONTRIBUTING.md`](../../CONTRIBUTING.md) — contribution guidelines, including fuzzing expectations.