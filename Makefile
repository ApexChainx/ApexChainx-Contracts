# Makefile for apexchainx_calculator
#
# Convenience wrappers around the common Soroban tasks used by contributors.
# Each target mirrors the command run in `justfile` and CI so local behavior
# is deterministic and reproducible.
#
# Targets:
#   help    - List available targets (default target).
#   test    - Run the library unit tests (CI: `cargo test --lib` in the
#             `apexchainx_calculator` crate).
#   fmt     - Check/apply Rust formatting (CI: `cargo fmt --check`).
#   clippy  - Run Clippy with warnings denied (CI: `cargo clippy --all-targets -- -D warnings`).
#   wasm    - Build the contract for the wasm32 target (CI: `cargo build --target wasm32-unknown-unknown`).
#
# Usage:
#   make            # same as `make help`
#   make test
#   make fmt
#   make clippy
#   make wasm

.DEFAULT_GOAL := help

.PHONY: help test fmt clippy wasm

help:
	@echo "Available targets:"
	@echo "  help    - Show this help message (default)"
	@echo "  test    - Run library unit tests (cd apexchainx_calculator && cargo test --lib)"
	@echo "  fmt     - Format Rust sources (cargo fmt)"
	@echo "  clippy  - Lint all targets, denying warnings (cargo clippy --all-targets -- -D warnings)"
	@echo "  wasm    - Build for wasm32-unknown-unknown (cargo build --target wasm32-unknown-unknown)"

test:
	cd apexchainx_calculator && cargo test --lib

fmt:
	cargo fmt

clippy:
	cargo clippy --all-targets -- -D warnings

wasm:
	cargo build --target wasm32-unknown-unknown