# Deployment Runbook

For upgrades of a live contract, use [UPGRADE_PLAYBOOK.md](UPGRADE_PLAYBOOK.md).

## 1. Capture the artifact hash

- [ ] CI is green on the release commit.
- [ ] Build once and record the hash:

```bash
just wasm-release
WASM=target/wasm32-unknown-unknown/release/apexchainx_calculator.wasm
sha256sum "$WASM" | tee manifest.sha256
```

## 2. Testnet dry run

- [ ] Deploy that same file, initialize it, and check the result:

```bash
ID=$(stellar contract deploy --wasm "$WASM" --network testnet --source "$KEY")
stellar contract invoke --id "$ID" --network testnet --source "$KEY" -- initialize --admin "$ADMIN" --operator "$OPERATOR"
stellar contract invoke --id "$ID" --network testnet --source "$KEY" -- get_contract_info
```

## 3. Publish

- [ ] `sha256sum -c manifest.sha256` still passes, so the tested file is the shipped one.
- [ ] Attach the WASM and `manifest.sha256` to the GitHub release
      ([RELEASE_PROVENANCE_POLICY.md](RELEASE_PROVENANCE_POLICY.md)).
