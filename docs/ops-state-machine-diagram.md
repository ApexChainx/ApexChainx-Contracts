# Ops State Machine

Pause and freeze are independent flags, so both can be set at once. Checked
against the guards in [`lib.rs`](../apexchainx_calculator/src/lib.rs), [`governance.rs`](../apexchainx_calculator/src/governance.rs)
and [`config_freeze.rs`](../apexchainx_calculator/src/config_freeze.rs).

```mermaid
stateDiagram-v2
    state "Pause flag" as P {
        [*] --> Running
        Running --> Paused : pause (admin)
        Paused --> Running : unpause (admin)
    }
    state "Freeze flag" as F {
        [*] --> Thawed
        Thawed --> Frozen : freeze_config (admin)
        Frozen --> Thawed : unfreeze_config (admin)
    }
```

| State | Blocked calls | Error |
|---|---|---|
| Paused | `calculate_sla` only | `ContractPaused` (6) |
| Frozen | `set_config`, custom severity writes, `set_operator`, propose/accept admin or operator, `renounce_admin` | `ConfigFrozen` (16) |

Proposals expire after 90 days (`ProposalExpired`, 20). `renounce_admin` is permanent,
and a paused contract then stays paused.

Full lifecycle: [CONTRACT_LIFECYCLE.md](CONTRACT_LIFECYCLE.md).
