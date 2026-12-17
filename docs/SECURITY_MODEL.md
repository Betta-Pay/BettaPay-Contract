# BettaPay Contracts Security Model

This document consolidates the threat model, trust boundaries, operational guards, and verified security invariants for `settlement_contract`, `governance_contract`, and `bettapay_common`.

For vulnerability reporting and the Governance Trap incident runbook, see [SECURITY.md](../SECURITY.md).

## Trust Root and Actor Boundaries

| Actor | Capabilities | Trust Boundary / Constraints |
| :--- | :--- | :--- |
| **Multisig Admins** (`DataKey::Admins`, `DataKey::Threshold`) | Manage merchants, settlement rules, default rules, pause/unpause, pruning, and schedule/cancel timelocked operations. | Every privileged call requires `>= threshold` distinct authorized admin signatures. High-impact changes (WASM upgrades, admin set transfers, governance updates) are gated behind a mandatory timelock. |
| **Recovery Address** (`DataKey::RecoveryAddress`) | Initiate, execute, or cancel emergency admin recovery (`initiate_recovery`, `execute_recovery`, `cancel_recovery`). | Cannot directly move funds, alter fee rules, or bypass the 7-day `RECOVERY_DELAY_SECONDS` cooldown. Acts as the emergency veto authority against compromised admins. |
| **Governance Contract** (`DataKey::Governance`) | Provides protocol-wide `FeeConfig` ceilings and anchor/system parameters queried by `settlement_contract`. | Treated as an external cross-contract dependency: rule-writing and scheduling paths **fail closed** (`GovernanceCallFailed`) on governance errors, while payment ingestion and fee split reads **fail open** to cached/bootstrap defaults. |
| **Merchants** | Register payment references (`store_payment_reference`) and query fee splits. | Scoped strictly to their own merchant identity; cannot modify settlement rules, alter global config, or read/write other merchants' state. |
| **Permissionless Callers / Indexers** | Execute matured scheduled operations (`execute`) and read public payment references (`get_payment_reference`, `get_payments`) with a 32-byte bearer reference. | Cannot accelerate timelocks or read orphaned/archived merchant payments (`PaymentOrphaned`). |

## Timelock and Recovery Guarantees

- **Minimum timelock floor:** `MIN_TIMELOCK_DELAY_SECONDS = DEFAULT_TIMELOCK_DELAY_SECONDS = 7 * 24 * 60 * 60` (7 days). `schedule()` rejects shorter delays with `SettlementError::ExecutionNotReady`.
- **Recovery veto ordering:** `RECOVERY_DELAY_SECONDS = 7 * 24 * 60 * 60` (7 days) matches the minimum timelock delay so the recovery address always has time to replace compromised admins and cancel malicious pending operations before any scheduled upgrade or admin transfer can execute.
- **Maximum timelock ceiling:** `MAX_TIMELOCK_DELAY_SECONDS` (30 days, derived from `SCHEDULED_OP_TTL_BUMP`) prevents indefinitely stuck queue slots (`SettlementError::ExecutionDelayTooLong`).
- **Payload & batch bounds:** `MAX_SCHEDULED_OPERATION_PAYLOAD_LEN = 4_096` bytes caps XDR payload size per queued operation (`PayloadTooLarge`), and `MAX_CANCEL_ALL_BATCH = 50` bounds incident-response batch cancellations.
- See [Scheduled Operation Lifecycle](scheduled-operation-lifecycle.md) and [Admin Recovery Lifecycle](recovery-lifecycle.md) for full state machines.

## Fee Bounds and Arithmetic Invariants

- **Shared protocol bounds** (`bettapay_common/src/constants.rs`):
  - `BPS_DENOMINATOR = 10_000` (100%)
  - `MIN_FEE_BPS = 5` (0.05%)
  - `MAX_FEE_BPS = 5_000` (50%)
  - `MIN_PAYMENT_AMOUNT = 100` base units (prevents dust rounding distortion where ceil-rounded fees could approach 100% of gross).
- **Governance ceiling:** Both `governance_contract` and `settlement_contract` enforce `[MIN_FEE_BPS, MAX_FEE_BPS]` independently; settlement additionally validates rules against governance's `FeeConfig` ceiling when configured.
- **Conservative rounding:** Fee legs round up (`calculate_fee_ceil`) and checked/overflow-safe arithmetic is compiled with `overflow-checks = true` in `[profile.release]`. See [FEE_ROUNDING.md](../FEE_ROUNDING.md).
- **4-tier fallback:** Fee resolution falls back deterministically from merchant rule → default rule → governance config → `BOOTSTRAP_DEFAULT_RULE` (`100` bps platform, `5` bps network, `0` delay, `auto_settle = false`). See [Bootstrap Fallback Semantics](bootstrap-fallback.md).

## Reentrancy, Upgrade, and External Call Guards

- **Soroban host reentrancy protection:** Soroban forbids re-entering a contract already on the call stack, and neither contract invokes arbitrary user-supplied callbacks during state transitions.
- **Upgrade interface probe:** `upgrade` probes the candidate WASM with `supports_interface(SUPPORTED_INTERFACE_VERSION)` (`1`) before committing the swap; incompatible or trapping WASM is rejected with `InvalidWasmInterface`.
- **Pause & pause-exempt operations:** Emergency `pause(reason)` (bounded to `0..=MAX_PAUSE_REASON` = `99`) halts normal mutating paths while keeping recovery, unpause, and incident-response operations reachable per [PAUSE_EXEMPT_OPERATIONS.md](PAUSE_EXEMPT_OPERATIONS.md).

## Tombstone and Storage Invariants

- **Merchant archiving:** `unregister_merchant` deletes the live `Merchant` marker and writes a persistent `ArchivedMerchant` tombstone.
- **Orphaned payment guard:** `get_payment_reference` and `get_payments` enforce `assert_payments_readable`; reads for unregistered or tombstoned merchants fail with `SettlementError::PaymentOrphaned`, even if the tombstone later expires.
- **Pruning isolation:** `prune_payment` / `prune_payments` (up to `MAX_PAYMENTS_BATCH = 100`, freeing capacity under `MAX_PAYMENTS_PER_MERCHANT = 10_000`) never clear an `ArchivedMerchant` tombstone. See [Archive and Tombstone Semantics](archive-and-tombstones.md) and [Storage TTL Policy](STORAGE_AND_TTL.md).

## Key Invariants Verified by Tests

The workspace unit and property (`proptest`) test suites verify:
1. **Fee split conservation & bounds:** `platform_fee + network_fee + merchant_payout == gross_amount`, fees obey `[MIN_FEE_BPS, MAX_FEE_BPS]` and ceiling rounding, and amounts below `MIN_PAYMENT_AMOUNT` are rejected.
2. **Multisig & authorization:** Threshold enforcement rejects duplicate signers, non-admins, and insufficient approval counts.
3. **Timelock & recovery safety:** Operations cannot execute before `eta`, duplicate vs. collision hashes return distinct errors, and recovery cancels or vetoes pending admin schedules.
4. **Pause & tombstone enforcement:** Paused state blocks non-exempt writes; archived merchants always reject payment reads with `PaymentOrphaned` until explicitly re-registered.
5. **Interface & constant parity:** CI verifies `scripts/check_interface_parity.sh`, `scripts/check_storage_docs.sh`, `scripts/check_documented_constants.sh`, and `cargo deny check`.
