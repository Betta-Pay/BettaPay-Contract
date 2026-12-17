# Soroban Storage TTL Policy and Rent Renewal Operations

This document specifies the Soroban storage Time-To-Live (TTL) thresholds, bump durations, and mainnet rent-renewal operational practices for `settlement_contract` and `governance_contract`.

All numeric values below are sourced directly from [`bettapay_common/src/constants.rs`](../bettapay_common/src/constants.rs) and [`settlement_contract/src/policy.rs`](../settlement_contract/src/policy.rs).

## Protocol Time Base

| Constant | Defined In | Value | Equivalent |
| :--- | :--- | ---: | :--- |
| `LEDGERS_PER_DAY` | `bettapay_common/src/constants.rs` | `17_280` ledgers | ~1 day (at 5s/ledger close) |
| `TTL_THRESHOLD_LEDGERS` | `bettapay_common/src/constants.rs` | `241_920` ledgers (`17_280 * 14`) | ~14 days |
| `TTL_BUMP_LEDGERS` | `bettapay_common/src/constants.rs` | `518_400` ledgers (`17_280 * 30`) | ~30 days |

## TTL Threshold and Bump Matrix

| Storage Category | Threshold Constant | Threshold (ledgers / days) | Bump Constant | Bump (ledgers / days) | Storage Tier |
| :--- | :--- | :--- | :--- | :--- | :--- |
| Instance (read-extending admin/governance/recovery reads) | `READ_INSTANCE_TTL_THRESHOLD` | `50_000` (~2.89 days) | `READ_INSTANCE_TTL_BUMP` | `100_000` (~5.79 days) | Instance |
| Instance / Persistent (protocol default) | `TTL_THRESHOLD_LEDGERS` | `241_920` (~14 days) | `TTL_BUMP_LEDGERS` | `518_400` (~30 days) | Instance / Persistent |
| Settlement Rules (`Rule`, `DefaultRule`) | `RULE_TTL_THRESHOLD` | `241_920` (~14 days) | `RULE_TTL_BUMP` | `518_400` (~30 days) | Persistent |
| Merchants & Tombstones (`Merchant`, `ArchivedMerchant`) | `MERCHANT_TTL_THRESHOLD` | `241_920` (~14 days) | `MERCHANT_TTL_BUMP` | `518_400` (~30 days) | Persistent |
| Payment References (`Payment`) | `PAYMENT_TTL_THRESHOLD` | `241_920` (~14 days) | `PAYMENT_TTL_BUMP` | `518_400` (~30 days) | Persistent |
| Scheduled Operations (`ScheduledOperation`) | `SCHEDULED_OP_TTL_THRESHOLD` | `241_920` (~14 days) | `SCHEDULED_OP_TTL_BUMP` | `518_400` (~30 days) | Persistent |

### Derived Timelock & State Bounds

- `MAX_TIMELOCK_DELAY_SECONDS` (`2_592_000` seconds = 30 days) is derived directly from `SCHEDULED_OP_TTL_BUMP / LEDGERS_PER_DAY * 86_400`, ensuring a scheduled operation's delay never exceeds the 30-day TTL window granted when it is queued.
- `MAX_PAYMENTS_PER_MERCHANT = 10_000` bounds per-merchant persistent rent exposure; admins can reclaim slots with `prune_payment` or `prune_payments` (up to `MAX_PAYMENTS_BATCH = 100` entries per call).
- `MAX_SCHEDULED_OPERATION_PAYLOAD_LEN = 4_096` bytes bounds persistent storage footprint per queued operation, and `MAX_CANCEL_ALL_BATCH = 50` bounds batch cancellation gas.

## Read-Extending vs. No-Bump Getters

Soroban only writes a TTL extension when an entry's remaining lifetime is strictly below the threshold passed to `extend_ttl(threshold, bump)`. Entries above threshold incur no write cost.

- **Mutating methods** (`init`, `register_merchant`, `unregister_merchant`, `set_settlement_rule`, `set_default_rule`, `store_payment_reference`, `schedule`, `execute`, `cancel`, `initiate_recovery`, `execute_recovery`, `pause`, `unpause`, `upgrade`, `migrate`): extend the instance TTL and the touched persistent entry's TTL using the corresponding `*_TTL_THRESHOLD` / `*_TTL_BUMP` policy.
- **Read-extending getters**:
  - Single/batch payment reads (`get_payment_reference`, `get_payments`) extend surviving payment entries using `PAYMENT_TTL_THRESHOLD` / `PAYMENT_TTL_BUMP` after passing `assert_payments_readable`.
  - Admin, governance, and recovery instance reads use the shorter `READ_INSTANCE_TTL_THRESHOLD` (`50_000`) / `READ_INSTANCE_TTL_BUMP` (`100_000`) policy so inactive instance-side reads remain evictable in days rather than weeks.
- **No-bump / pure simulation getters**:
  - Pure queries and simulation helpers (such as `supports_interface`, `get_capabilities`, `is_paused`, and read-only fee previews that do not mutate storage) do not bump persistent entries, keeping off-chain RPC simulations footprint-minimal and preventing dormant or archived records from being kept alive unintentionally.

## Mainnet Rent Renewal & Archival Operations

1. **Instance liveness (critical):** Keep both `settlement_contract` and `governance_contract` instance entries renewed well before their TTL reaches zero. Because instance reads use `READ_INSTANCE_TTL_BUMP = 100_000` (~5.8 days) and writes use `TTL_BUMP_LEDGERS = 518_400` (~30 days), run an automated keeper check at least **every 2–3 days** for instance TTL and extend with `soroban contract extend` whenever remaining lifetime drops below `50_000` ledgers.
2. **Active merchant & rule entries:** Any active merchant whose rules or payments are touched at least once every 14 days automatically stays warm for 30 days. For low-volume merchants or long-lived default rules, schedule a weekly renewal job checking persistent TTL against `TTL_THRESHOLD_LEDGERS` (`241_920`).
3. **Scheduled operations:** Queued timelocked operations receive a 30-day bump (`SCHEDULED_OP_TTL_BUMP`) at `schedule()` time, matching `MAX_TIMELOCK_DELAY_SECONDS`. Execute or cancel them promptly once their delay elapses.
4. **Archived entries & tombstones:**
   - If a persistent entry expires past its TTL, it is archived by Soroban and must be restored via `soroban contract restore` before contract calls can read it.
   - Unregistering a merchant writes an `ArchivedMerchant` tombstone (14-day threshold / 30-day bump). See [Archive and Tombstone Semantics](archive-and-tombstones.md) and [Storage Key Ownership](storage-key-ownership.md) for key ownership and `PaymentOrphaned` read behavior.
