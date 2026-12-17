# Multisig Governance & Timelock Operations Runbook

This runbook covers day-to-day administrative operations across `GovernanceContract` and `SettlementContract`, including multisig threshold updates, admin rotation, fee and anchor configuration, and the 7-day timelock workflow (`schedule`, `execute`, `cancel`, `cancel_all`).

## Multisig Authentication Model

Both contracts store an ordered admin list (`Vec<Address>`) and a signing threshold (`u32`, `1 <= threshold <= admins.len()`). Every privileged call accepts `signers: Vec<Address>`:

- Every address in `signers` must belong to the current admin set and be unique.
- `signers.len()` must be at least `get_threshold()`.
- Every address in `signers` must authorize the Soroban invocation (`require_auth()`).
- `signers[0]` is recorded as the acting `admin` in emitted events.

Inspect current governance state before any change:

```bash
stellar contract invoke --id <CONTRACT_ID> --network <NETWORK> -- get_admin
stellar contract invoke --id <CONTRACT_ID> --network <NETWORK> -- get_threshold
stellar contract invoke --id <CONTRACT_ID> --network <NETWORK> -- get_recovery_address
```

## Direct Admin Operations

### 1. Update Multisig Threshold (`change_threshold`)

Available on both `GovernanceContract` and `SettlementContract`:

```bash
stellar contract invoke \
  --id <CONTRACT_ID> \
  --source <PRIMARY_ADMIN> \
  --network <NETWORK> \
  -- change_threshold \
  --signers '["<ADMIN_1>","<ADMIN_2>"]' \
  --new_threshold 3
```

Emits `threshold_changed` with data `(current_threshold, new_threshold)`.

### 2. Rotate Admins (`transfer_admin`)

Replaces the full admin set and threshold atomically on either contract:

```bash
stellar contract invoke \
  --id <CONTRACT_ID> \
  --source <PRIMARY_ADMIN> \
  --network <NETWORK> \
  -- transfer_admin \
  --signers '["<OLD_ADMIN_1>","<OLD_ADMIN_2>"]' \
  --new_admins '["<NEW_ADMIN_1>","<NEW_ADMIN_2>","<NEW_ADMIN_3>"]' \
  --new_threshold 2
```

Emits `admin_transferred` with `AdminTransferred { old_admins, new_admins }`.

### 3. Rotate Recovery Address (`update_recovery_address`)

```bash
stellar contract invoke \
  --id <CONTRACT_ID> \
  --source <PRIMARY_ADMIN> \
  --network <NETWORK> \
  -- update_recovery_address \
  --signers '["<ADMIN_1>","<ADMIN_2>"]' \
  --new_recovery <NEW_RECOVERY_ADDRESS>
```

Emits `recovery_address_updated` with topics `(Symbol("recovery_address_updated"), new_recovery)` and data `admin`.

### 4. Fee Configuration & Anchors (`GovernanceContract`)

Update protocol fee configuration:

```bash
stellar contract invoke \
  --id <GOVERNANCE_CONTRACT_ID> \
  --source <PRIMARY_ADMIN> \
  --network <NETWORK> \
  -- set_fee_config \
  --signers '["<ADMIN_1>","<ADMIN_2>"]' \
  --config '{"fee_bps":50,"fee_recipient":"<TREASURY_ADDRESS>"}'
```

Upsert or remove a trusted asset anchor:

```bash
# Upsert anchor
stellar contract invoke \
  --id <GOVERNANCE_CONTRACT_ID> \
  --source <PRIMARY_ADMIN> \
  --network <NETWORK> \
  -- upsert_anchor \
  --signers '["<ADMIN_1>","<ADMIN_2>"]' \
  --asset <ASSET_CONTRACT_ID> \
  --anchor <ANCHOR_ADDRESS>

# Remove anchor
stellar contract invoke \
  --id <GOVERNANCE_CONTRACT_ID> \
  --source <PRIMARY_ADMIN> \
  --network <NETWORK> \
  -- remove_anchor \
  --signers '["<ADMIN_1>","<ADMIN_2>"]' \
  --asset <ASSET_CONTRACT_ID>
```

Update or remove a system parameter (e.g. `bypass_gov_fees`):

```bash
stellar contract invoke \
  --id <GOVERNANCE_CONTRACT_ID> \
  --source <PRIMARY_ADMIN> \
  --network <NETWORK> \
  -- update_system_param \
  --signers '["<ADMIN_1>","<ADMIN_2>"]' \
  --key <PARAM_SYMBOL> \
  --value <INT_VALUE>
```

## 7-Day Timelock Operations (`SettlementContract`)

`SettlementContract` provides a timelocked queue for sensitive operations with a minimum delay of `MIN_TIMELOCK_DELAY_SECONDS = 604800` (7 days). See [scheduled-operation-lifecycle.md](./scheduled-operation-lifecycle.md) for the full state machine and expiration rules.

Supported `Operation` variants (`settlement_contract/src/types.rs`):

- `UpdateGovernance(Address)`
- `CancelRecovery`
- `TransferAdmin(Vec<Address>, u32)`
- `Upgrade(BytesN<32>)`
- `RegisterMerchant(Address)`
- `UnregisterMerchant(Address)`
- `SetSettlementRule(Address, SettlementRule)`
- `ClearSettlementRule(Address)`
- `SetDefaultRule(SettlementRule)`

### 1. Schedule an Operation (`schedule`)

```bash
# Example: schedule a contract upgrade 7 days (604800s) in the future
stellar contract invoke \
  --id <SETTLEMENT_CONTRACT_ID> \
  --source <PRIMARY_ADMIN> \
  --network <NETWORK> \
  -- schedule \
  --signers '["<ADMIN_1>","<ADMIN_2>"]' \
  --operation '{"Upgrade":"<NEW_WASM_HASH_HEX>"}' \
  --delay 604800
```

Emits `op_scheduled` with topics `(Symbol("op_scheduled"), op_hash)` and data `(caller, execute_at)`. Record the exact `operation` payload and `execute_at` timestamp.

### 2. Execute a Ready Operation (`execute`)

After `ledger.timestamp >= execute_at` (and before the grace/expiry window closes):

```bash
stellar contract invoke \
  --id <SETTLEMENT_CONTRACT_ID> \
  --source <PRIMARY_ADMIN> \
  --network <NETWORK> \
  -- execute \
  --signers '["<ADMIN_1>","<ADMIN_2>"]' \
  --operation '{"Upgrade":"<NEW_WASM_HASH_HEX>"}'
```

Emits `op_executed` alongside the underlying operation's event (for example `contract_upgraded` or `admin_transferred`).

### 3. Cancel a Single Operation (`cancel`)

```bash
stellar contract invoke \
  --id <SETTLEMENT_CONTRACT_ID> \
  --source <PRIMARY_ADMIN> \
  --network <NETWORK> \
  -- cancel \
  --signers '["<ADMIN_1>","<ADMIN_2>"]' \
  --operation '{"Upgrade":"<NEW_WASM_HASH_HEX>"}'
```

Emits `op_cancelled` with topics `(Symbol("op_cancelled"), op_hash)` and data `caller`.

### 4. Batch-Cancel Pending Operations (`cancel_all`)

`cancel_all(signers, operations)` cancels up to `MAX_CANCEL_ALL_BATCH = 50` scheduled operations in a single call and returns the count of operations actually cancelled:

```bash
stellar contract invoke \
  --id <SETTLEMENT_CONTRACT_ID> \
  --source <PRIMARY_ADMIN> \
  --network <NETWORK> \
  -- cancel_all \
  --signers '["<ADMIN_1>","<ADMIN_2>"]' \
  --operations '[{"Upgrade":"<HASH_1>"},{"UpdateGovernance":"<GOV_ADDR>"}]'
```

When at least one operation is removed, emits `op_cancelled` with topics `(Symbol("op_cancelled"),)` and data `(caller, cancelled_count)`.
