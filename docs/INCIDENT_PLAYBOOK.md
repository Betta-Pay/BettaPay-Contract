# Emergency Pause and Admin Recovery Incident Playbook

This playbook provides step-by-step procedures for responding to live security or operational incidents on `GovernanceContract` and `SettlementContract`: emergency pausing, pause reason codes, toggling `bypass_gov_fees`, and executing or cancelling the 7-day admin recovery flow.

## 1. Emergency Pause

Pausing halts normal state-mutating operations while keeping pause-exempt safety actions available (see [PAUSE_EXEMPT_OPERATIONS.md](./PAUSE_EXEMPT_OPERATIONS.md)).

### Pause Reason Codes

`bettapay_common::constants` bounds the numeric pause reason attached to `paused` events:

- `PAUSE_REASON_NONE = 0` — default/unspecified reason (used by `GovernanceContract::pause(signers)` and when no specific reason code is provided).
- `1..=99` (`MAX_PAUSE_REASON = 99`) — operator-assigned machine-readable incident category codes accepted by `SettlementContract::pause(signers, reason)` (values `> 99` are rejected with `InvalidPauseReason`).

Recommended operational convention for `SettlementContract::pause(signers, reason)`:

| Reason code | Category | Typical trigger |
| --- | --- | --- |
| `0` | Unspecified (`PAUSE_REASON_NONE`) | General precautionary halt |
| `1` | Security / exploit containment | Suspected unauthorized activity or contract bug |
| `2` | Governance / cross-contract issue | Governance contract paused or returning bad fee rules |
| `3` | Anchor / liquidity incident | Asset anchor outage or settlement rail disruption |
| `4` | Scheduled maintenance / migration | Planned upgrade or schema migration window |

### Pausing `SettlementContract`

```bash
stellar contract invoke \
  --id <SETTLEMENT_CONTRACT_ID> \
  --source <PRIMARY_ADMIN> \
  --network <NETWORK> \
  -- pause \
  --signers '["<ADMIN_1>","<ADMIN_2>"]' \
  --reason 1
```

Emits `paused` (`PAUSED_EVENT`) with topics `(Symbol("paused"),)` and data `(admin_address, true, reason)`.

### Pausing `GovernanceContract`

```bash
stellar contract invoke \
  --id <GOVERNANCE_CONTRACT_ID> \
  --source <PRIMARY_ADMIN> \
  --network <NETWORK> \
  -- pause \
  --signers '["<ADMIN_1>","<ADMIN_2>"]'
```

Emits `paused` (`PAUSED_EVENT`) with topics `(Symbol("paused"),)` and data `(admin_address, true, 0)`.

### Verifying Pause State and Unpausing

```bash
# Verify pause state
stellar contract invoke --id <CONTRACT_ID> --network <NETWORK> -- is_paused

# Unpause once incident is resolved and verified
stellar contract invoke \
  --id <CONTRACT_ID> \
  --source <PRIMARY_ADMIN> \
  --network <NETWORK> \
  -- unpause \
  --signers '["<ADMIN_1>","<ADMIN_2>"]'
```

`unpause` emits `unpaused` (`UNPAUSED_EVENT`) with topics `(Symbol("unpaused"),)` and data `(admin_address, false)`.

## 2. Circuit Breaker: `bypass_gov_fees`

When `GovernanceContract` is paused, degraded, or returning an invalid fee configuration, `SettlementContract` supports a governance-controlled circuit breaker via the `bypass_gov_fees` system parameter on `GovernanceContract` (`settlement_contract/src/storage.rs`).

- When `get_system_param("bypass_gov_fees") == Some(1)`, `SettlementContract` skips cross-contract fee lookups against `GovernanceContract` and falls back to its local merchant/default/bootstrap settlement rule.
- When unset or set to `0`, `SettlementContract` resumes normal governance fee resolution.

### Enabling `bypass_gov_fees`

```bash
stellar contract invoke \
  --id <GOVERNANCE_CONTRACT_ID> \
  --source <PRIMARY_ADMIN> \
  --network <NETWORK> \
  -- update_system_param \
  --signers '["<ADMIN_1>","<ADMIN_2>"]' \
  --key bypass_gov_fees \
  --value 1
```

> **Note:** If `GovernanceContract` itself is paused, `update_system_param` is blocked while paused; either enable `bypass_gov_fees` before pausing governance or unpause governance long enough to toggle the flag and confirm settlement behavior.

### Disabling `bypass_gov_fees` After Recovery

```bash
stellar contract invoke \
  --id <GOVERNANCE_CONTRACT_ID> \
  --source <PRIMARY_ADMIN> \
  --network <NETWORK> \
  -- update_system_param \
  --signers '["<ADMIN_1>","<ADMIN_2>"]' \
  --key bypass_gov_fees \
  --value 0
```

(Or remove the parameter entirely via `remove_system_param`.)

## 3. 7-Day Admin Recovery Procedure

If the active multisig admin keys are lost or compromised, the designated `recovery_address` can replace the admin set after a mandatory 7-day timelock (`RECOVERY_TIMELOCK = 604800` seconds). Recovery operations remain callable even while a contract is paused (see [recovery-lifecycle.md](./recovery-lifecycle.md)).

### Step 1: Initiate Recovery (Recovery Address Only)

```bash
stellar contract invoke \
  --id <CONTRACT_ID> \
  --source <RECOVERY_ADDRESS> \
  --network <NETWORK> \
  -- initiate_recovery \
  --new_admin <NEW_ADMIN_ADDRESS>
```

- Requires `recovery_address.require_auth()`.
- Stores `PendingRecovery { new_admin, execute_after: now + 604800, initiated_by: recovery_address }`.
- Emits `recovery_initiated` with data `(recovery_address, new_admin, execute_after)`.

### Step 2: Monitor During the 7-Day Window (or Cancel if Unauthorized)

If recovery was triggered in error or by a compromised recovery key, cancel it before `execute_after`:

```bash
# Authorised by either the current multisig admins OR the `initiated_by` recovery address
stellar contract invoke \
  --id <CONTRACT_ID> \
  --source <SIGNER> \
  --network <NETWORK> \
  -- cancel_recovery \
  --signers '["<ADMIN_1>","<ADMIN_2>"]'
```

- On `SettlementContract`, admins can also schedule `Operation::CancelRecovery` through the timelock.
- Emits `recovery_cancelled` with data `canceller`.

### Step 3: Execute Recovery (After `execute_after`)

Once the ledger timestamp reaches or exceeds `execute_after`, complete the handover:

```bash
stellar contract invoke \
  --id <CONTRACT_ID> \
  --source <EXECUTOR> \
  --network <NETWORK> \
  -- execute_recovery
```

- Replaces the admin set with `[new_admin]` (threshold `1`), clears `PendingRecovery`, and emits `recovery_executed` with `AdminTransferred { old_admins, new_admins }`.
- Immediately rotate to a full multisig admin set and threshold via `transfer_admin` and rotate `recovery_address` via `update_recovery_address` if the recovery key was exposed.
