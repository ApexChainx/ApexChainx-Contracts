# State Machine

This document describes the state machine of the ApexChainX calculator contract: the pause/freeze flags, the governance role lifecycle, and the guards that gate state-changing calls. It is derived from the current contract implementation in:

- [`apexchainx_calculator/src/lib.rs`](../apexchainx_calculator/src/lib.rs) — contract entry points and pause/unpause handling
- [`apexchainx_calculator/src/governance.rs`](../apexchainx_calculator/src/governance.rs) — role proposals, acceptance, renouncement, and governance guards
- [`apexchainx_calculator/src/config_freeze.rs`](../apexchainx_calculator/src/config_freeze.rs) — `freeze_config` / `unfreeze_config` and the `ConfigFrozen` guard

Related documentation:

- [Ops state machine diagram](./ops-state-machine-diagram.md)
- [Contract lifecycle](./CONTRACT_LIFECYCLE.md)

---

## 1. Contract-level flags

The contract exposes two independent boolean flags stored in contract storage:

| Flag | Set by | Cleared by | Effect when set |
| --- | --- | --- | --- |
| `paused` | `pause` | `unpause` | All mutating entry points reject with `ContractPaused`. Read-only calls remain available. |
| `config_frozen` | `freeze_config` | `unfreeze_config` | Configuration-mutating entry points reject with `ConfigFrozen`. |

Both flags are independent: a contract can be paused while config is frozen, or vice versa. Guards are evaluated in the order listed in the transition table below; the first failing guard determines the error returned.

---

## 2. State transition table

Columns: **state** (the flag/role condition before the call), **action** (the contract entry point), **guard** (the condition that must hold), **result** (the new state or the error returned).

### 2.1 Pause / unpause

| State | Action | Guard | Result |
| --- | --- | --- | --- |
| `paused = false` | `pause` | Caller is authorized admin/governance role | `paused = true` |
| `paused = true` | `pause` | Caller is authorized admin/governance role | Error: `ContractPaused` (already paused) |
| `paused = true` | `unpause` | Caller is authorized admin/governance role | `paused = false` |
| `paused = false` | `unpause` | Caller is authorized admin/governance role | No-op / success (already unpaused) |
| `paused = true` | any mutating entry point | `paused == false` | Error: `ContractPaused` |
| `paused = false` | any mutating entry point | `paused == false` | Proceeds to next guard |

### 2.2 Config freeze / unfreeze

| State | Action | Guard | Result |
| --- | --- | --- | --- |
| `config_frozen = false` | `freeze_config` | Caller is authorized admin/governance role; `paused == false` | `config_frozen = true` |
| `config_frozen = true` | `freeze_config` | Caller is authorized admin/governance role | Error: `ConfigFrozen` (already frozen) |
| `config_frozen = true` | `unfreeze_config` | Caller is authorized admin/governance role; `paused == false` | `config_frozen = false` |
| `config_frozen = false` | `unfreeze_config` | Caller is authorized admin/governance role | No-op / success (already unfrozen) |
| `config_frozen = true` | any config-mutating entry point | `config_frozen == false` | Error: `ConfigFrozen` |
| `config_frozen = false` | any config-mutating entry point | `config_frozen == false` | Proceeds to next guard |

### 2.3 Governance role lifecycle

| State | Action | Guard | Result |
| --- | --- | --- | --- |
| No pending proposal for `role` | `propose_role(role, candidate)` | Caller is current admin/governance role; `paused == false` | Pending proposal recorded with expiry |
| Pending proposal exists, not expired | `propose_role(role, candidate)` | Caller is current admin/governance role | Error: proposal already pending (or replaced per implementation) |
| Pending proposal exists, expired | `accept_role(role)` | Caller is `candidate`; `now <= proposal.expiry` | Error: `ProposalExpired` |
| Pending proposal exists, not expired | `accept_role(role)` | Caller is `candidate`; `now <= proposal.expiry`; `paused == false` | `role` assigned to `candidate`; proposal cleared |
| Pending proposal exists, not expired | `accept_role(role)` | Caller is not `candidate` | Error: unauthorized |
| Caller holds `role` | `renounce_role(role)` | Caller is current holder; `paused == false` | `role` cleared |
| Caller does not hold `role` | `renounce_role(role)` | Caller is current holder | Error: unauthorized |

> **Note:** `ProposalExpired` is returned when an acceptance is attempted after the proposal's expiry timestamp. Expired proposals must be re-proposed by an authorized caller.

### 2.4 Blocked-call error codes

| Error code | Triggered when |
| --- | --- |
| `ContractPaused` | Any mutating entry point is called while `paused == true`, or `pause` is called while already paused. |
| `ConfigFrozen` | Any config-mutating entry point is called while `config_frozen == true`, or `freeze_config` is called while already frozen. |
| `ProposalExpired` | `accept_role` is called for a proposal whose expiry has passed. |

---

## 3. Concrete examples

The examples below use the Soroban CLI. Replace `<CONTRACT_ID>`, `<ADMIN_SECRET>`, and `<CANDIDATE_ADDRESS>` with your deployment values.

### 3.1 Pause the contract

```bash
soroban contract invoke \
  --id <CONTRACT_ID> \
  --source <ADMIN_SECRET> \
  --network testnet \
  -- pause
```

### 3.2 Unpause the contract

```bash
soroban contract invoke \
  --id <CONTRACT_ID> \
  --source <ADMIN_SECRET> \
  --network testnet \
  -- unpause
```

### 3.3 Freeze configuration

```bash
soroban contract invoke \
  --id <CONTRACT_ID> \
  --source <ADMIN_SECRET> \
  --network testnet \
  -- freeze_config
```

### 3.4 Unfreeze configuration

```bash
soroban contract invoke \
  --id <CONTRACT_ID> \
  --source <ADMIN_SECRET> \
  --network testnet \
  -- unfreeze_config
```

### 3.5 Propose and accept a role

```bash
# Propose a candidate for a governance role
soroban contract invoke \
  --id <CONTRACT_ID> \
  --source <ADMIN_SECRET> \
  --network testnet \
  -- propose_role \
  --role admin \
  --candidate <CANDIDATE_ADDRESS>

# Candidate accepts the role before the proposal expires
soroban contract invoke \
  --id <CONTRACT_ID> \
  --source <CANDIDATE_SECRET> \
  --network testnet \
  -- accept_role \
  --role admin
```

### 3.6 Renounce a role

```bash
soroban contract invoke \
  --id <CONTRACT_ID> \
  --source <HOLDER_SECRET> \
  --network testnet \
  -- renounce_role \
  --role admin
```

---

## 4. Guard evaluation order

For any mutating call, guards are evaluated in this order:

1. **Pause guard** — if `paused == true`, return `ContractPaused`.
2. **Config-freeze guard** — for config-mutating calls, if `config_frozen == true`, return `ConfigFrozen`.
3. **Authorization guard** — caller must hold the required role.
4. **Proposal guard** — for `accept_role`, the proposal must exist and not be expired (`ProposalExpired` otherwise).

This ordering means a paused contract always reports `ContractPaused` even if the config is also frozen.

---

## 5. Cross-references

- [Ops state machine diagram](./ops-state-machine-diagram.md) — visual representation of the transitions above.
- [Contract lifecycle](./CONTRACT_LIFECYCLE.md) — deployment, upgrade, and lifecycle context.
- [`apexchainx_calculator/src/lib.rs`](../apexchainx_calculator/src/lib.rs) — pause/unpause entry points and guard wiring.
- [`apexchainx_calculator/src/governance.rs`](../apexchainx_calculator/src/governance.rs) — role proposal, acceptance, renouncement, and expiry handling.
- [`apexchainx_calculator/src/config_freeze.rs`](../apexchainx_calculator/src/config_freeze.rs) — config freeze/unfreeze and `ConfigFrozen` guard.