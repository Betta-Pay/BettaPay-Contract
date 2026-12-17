# Contract Upgrade and Schema Migration Guide

This guide documents the safe Wasm upgrade flow, interface compatibility probing (`probe_supports_interface` / `SUPPORTED_INTERFACE_VERSION`), post-upgrade `SchemaVersion` migration (`migrate`), and rollback considerations for `GovernanceContract` and `SettlementContract`.

## Overview

Both `GovernanceContract` and `SettlementContract` upgrade their on-chain executable via Soroban's `env.deployer().update_current_contract_wasm(new_wasm_hash)`. Before replacing the active Wasm bytecode, both contracts enforce:

1. **Multisig admin authorization** (`verify_admin_auth(&env, &signers, threshold)`).
2. **Pause state check** — upgrades are blocked while paused unless using a pause-exempt path; see [PAUSE_EXEMPT_OPERATIONS.md](./PAUSE_EXEMPT_OPERATIONS.md).
3. **Interface compatibility probe** — `bettapay_common::upgrade::probe_supports_interface` verifies the candidate Wasm exports `supports_interface(SUPPORTED_INTERFACE_VERSION)` and returns `true`.

## Interface Version Probing (`probe_supports_interface`)

`SUPPORTED_INTERFACE_VERSION` is currently `1` in both contracts (`governance_contract` and `settlement_contract/src/policy.rs`).

When `upgrade(signers, new_wasm_hash)` (or a timelocked `Operation::Upgrade(new_wasm_hash)` in `SettlementContract`) executes:

1. `bettapay_common::upgrade::probe_supports_interface(&env, &new_wasm_hash, SUPPORTED_INTERFACE_VERSION)` deploys an ephemeral probe instance of `new_wasm_hash` in the current transaction context.
2. It invokes `supports_interface(1u32)` on the candidate bytecode.
3. If the candidate Wasm does not export `supports_interface`, traps, or returns `false`, `probe_supports_interface` returns `false` and `upgrade()` rejects the upgrade without mutating contract code or state.
4. Only when the probe returns `true` does the contract call `env.deployer().update_current_contract_wasm(new_wasm_hash)` and emit `contract_upgraded` (`CONTRACT_UPGRADED_EVENT`) with topics `(Symbol("contract_upgraded"), new_wasm_hash)` and data `caller`.

### Pre-Upgrade Checklist

1. Build the release Wasm and verify it stays within the Wasm size budget (see [wasm-size.md](./wasm-size.md)):
   ```bash
   stellar contract build
   ```
2. Install (upload) the new Wasm to the target network to obtain its 32-byte `NEW_WASM_HASH`:
   ```bash
   stellar contract upload \
     --wasm target/wasm32v1-none/release/governance_contract.wasm \
     --source <DEPLOYER> \
     --network <NETWORK>
   ```
3. Verify the uploaded candidate exposes `supports_interface(1) == true` and `version()` returns the expected release version on testnet/staging before targeting mainnet.

## Executing `upgrade()`

### GovernanceContract (Direct Multisig)

```bash
stellar contract invoke \
  --id <GOVERNANCE_CONTRACT_ID> \
  --source <PRIMARY_ADMIN> \
  --network <NETWORK> \
  -- upgrade \
  --signers '["<ADMIN_1>","<ADMIN_2>"]' \
  --new_wasm_hash <NEW_WASM_HASH_HEX>
```

### SettlementContract (Direct or 7-Day Timelock)

`SettlementContract` supports both direct multisig `upgrade(signers, new_wasm_hash)` and the timelocked path `schedule` / `execute` with `Operation::Upgrade(new_wasm_hash)` (minimum delay `DEFAULT_TIMELOCK_DELAY_SECONDS = 604800` / 7 days). Production upgrades should prefer the timelocked path so stakeholders can audit the candidate `new_wasm_hash` before execution.

```bash
# Direct multisig path
stellar contract invoke \
  --id <SETTLEMENT_CONTRACT_ID> \
  --source <PRIMARY_ADMIN> \
  --network <NETWORK> \
  -- upgrade \
  --signers '["<ADMIN_1>","<ADMIN_2>"]' \
  --new_wasm_hash <NEW_WASM_HASH_HEX>
```

## Schema Migration (`migrate()` and `SchemaVersion`)

Both contracts store `DataKey::SchemaVersion` in instance storage (initialized to `CURRENT_SCHEMA_VERSION` during `init`).

### Running `migrate()`

After `upgrade()` completes, run `migrate(signers)` if the release bumps `CURRENT_SCHEMA_VERSION`:

```bash
stellar contract invoke \
  --id <CONTRACT_ID> \
  --source <PRIMARY_ADMIN> \
  --network <NETWORK> \
  -- migrate \
  --signers '["<ADMIN_1>","<ADMIN_2>"]'
```

Behavior:

- Requires multisig admin authorization (`verify_admin_auth`).
- Reads stored `DataKey::SchemaVersion`.
  - If the stored version is already at `CURRENT_SCHEMA_VERSION`, `migrate` is a safe idempotent no-op (no state mutation).
  - If the stored version is below `CURRENT_SCHEMA_VERSION`, `migrate` runs any required storage transformations, writes `CURRENT_SCHEMA_VERSION` to `DataKey::SchemaVersion`, bumps instance TTL, and emits `migrated` (`MIGRATED_EVENT`) with topics `(Symbol("migrated"),)` and data `(admin, CURRENT_SCHEMA_VERSION)`.
  - If the stored version is higher than `CURRENT_SCHEMA_VERSION` (for example after an unsafe downgrade), `migrate` rejects the call to prevent corrupting newer storage layouts.

### Storage Compatibility Rules

- **Never rename or reorder `DataKey` enum variants** — Soroban serializes enum variants by identifier (`SCVal::Symbol`), so renaming breaks existing ledger entries.
- **Additive changes only** — add new `DataKey` variants or append fields via a versioned struct migration rather than mutating existing key encodings in place.
- See [storage-key-ownership.md](./storage-key-ownership.md) for the authoritative key layout.

## Rollback Considerations

1. **Before `migrate()` runs (code-only rollback):** If the new Wasm has a bug and `migrate()` has not changed storage layouts, admins can roll back by calling `upgrade(signers, PREVIOUS_WASM_HASH)` provided the previous Wasm still satisfies `supports_interface(SUPPORTED_INTERFACE_VERSION)`.
2. **After a breaking `SchemaVersion` migration:** Rolling back to older bytecode that expects a lower `SchemaVersion` will fail or misread migrated keys. Instead:
   - Immediately `pause` the affected contract (see [INCIDENT_PLAYBOOK.md](./INCIDENT_PLAYBOOK.md)).
   - Ship a forward-fix Wasm that reads the current `SchemaVersion` cleanly, upload it, and apply it via `upgrade()`.
3. **Always record `PREVIOUS_WASM_HASH`** and the pre-upgrade `SchemaVersion` before every production upgrade so an emergency rollback hash is immediately available.
