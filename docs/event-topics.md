# Event Topic Convention

This page defines the stable, indexer-facing event-topic contract for
`governance_contract` and `settlement_contract`. The topic registry is
[`bettapay_common::events`](../bettapay_common/src/events.rs), and its
`ALL_EVENT_TOPICS` slice is the canonical complete set. The registry and
contract tests pin both the spelling and membership of each topic.

## Topic layout

- `topic[0]` is the event name as a Soroban `Symbol`. Its value must come from
  a named `*_EVENT` constant in `bettapay_common::events`.
- `topic[1]` and subsequent topics carry entity identifiers or other values
  intended for filtering (for example an asset, merchant, or operation hash).
  An event without an identifier has only `topic[0]`.
- The event data payload carries the event details. Do not move payload fields
  into topics or change an existing payload shape as part of a topic rename.
- Contracts must not construct topic `Symbol`s from inline string literals.
  Import the registry constant instead. The topic conformity tests guard
  emitted topics, and the pinned full-set test makes additions deliberate.

## Canonical topics

Every topic in `ALL_EVENT_TOPICS` is listed below with its exact `topic[0]`
Symbol value, indexed keys (`topic[1..]`), and data payload shape verified
against `bettapay_common/src/events.rs`, `governance_contract`, and
`settlement_contract`.

### Shared topics

| Registry constant | `topic[0]` | Indexed keys (`topic[1..]`) | Data payload shape | Emitting contract(s) |
| --- | --- | --- | --- | --- |
| `INITIALIZED_EVENT` | `initialized` | *(none)* | `primary_admin: Address` | `governance_contract`, `settlement_contract` |
| `ADMIN_TRANSFERRED_EVENT` | `admin_transferred` | *(none)* | `AdminTransferred { old_admins: Vec<Address>, new_admins: Vec<Address> }` | `governance_contract`, `settlement_contract` |
| `PAUSED_EVENT` | `paused` | *(none)* | `(admin: Address, paused: bool /* true */, reason: u32)` | `governance_contract`, `settlement_contract` |
| `UNPAUSED_EVENT` | `unpaused` | *(none)* | `(admin: Address, paused: bool /* false */)` | `governance_contract`, `settlement_contract` |
| `RECOVERY_INITIATED_EVENT` | `recovery_initiated` | *(none)* | `(recovery_address: Address, new_admin: Address, execute_after: u64)` | `governance_contract`, `settlement_contract` |
| `RECOVERY_CANCELLED_EVENT` | `recovery_cancelled` | *(none)* | `canceller: Address` | `governance_contract`, `settlement_contract` |
| `RECOVERY_EXECUTED_EVENT` | `recovery_executed` | *(none)* | `AdminTransferred { old_admins: Vec<Address>, new_admins: Vec<Address> }` | `governance_contract`, `settlement_contract` |
| `CONTRACT_UPGRADED_EVENT` | `contract_upgraded` | `new_wasm_hash: BytesN<32>` | `caller: Address` | `governance_contract`, `settlement_contract` |
| `THRESHOLD_CHANGED_EVENT` | `threshold_changed` | *(none)* | `(current_threshold: u32, new_threshold: u32)` | `governance_contract`, `settlement_contract` |
| `RECOVERY_ADDRESS_UPDATED_EVENT` | `recovery_address_updated` | `new_recovery: Address` | `admin: Address` | `governance_contract`, `settlement_contract` |
| `MIGRATED_EVENT` | `migrated` | *(none)* | `(admin: Address, schema_version: u32)` | `governance_contract`, `settlement_contract` |

`initialized` is emitted once by each contract's `init` with the primary
admin address as its data payload, so indexers can decode it identically for
both contracts.

`migrated` is emitted by `migrate()` in both `governance_contract` and
`settlement_contract` when `DataKey::SchemaVersion` advances to
`CURRENT_SCHEMA_VERSION`.

### `paused` and `unpaused` payloads

The pause lifecycle events intentionally have different data tuple arities:

- `paused`: `(admin_address, true, reason)` — the third field is the bounded
  numeric pause reason (`0..=MAX_PAUSE_REASON`, where `0` is `PAUSE_REASON_NONE`).
  `GovernanceContract::pause` always passes `0`; `SettlementContract::pause`
  passes the caller-supplied reason code.
- `unpaused`: `(admin_address, false)` — there is no reason field.

Both events have only their event-name Symbol in `topic[0]`. Consumers must
decode each payload using its own schema rather than assuming matching tuple
shapes. Unit tests in `bettapay_common::events` pin both tuple arities.

### Governance-only topics

| Registry constant | `topic[0]` | Indexed keys (`topic[1..]`) | Data payload shape | Emitting contract |
| --- | --- | --- | --- | --- |
| `SYS_PARAM_UPDATED_EVENT` | `sys_param_updated` | `key: Symbol` | `(admin: Address, previous_value: Option<i128>, value: i128)` | `governance_contract` |
| `SYS_PARAM_REMOVED_EVENT` | `sys_param_removed` | `key: Symbol` | `(admin: Address, previous_value: i128)` | `governance_contract` |
| `FEE_CONFIG_UPDATED_EVENT` | `fee_config_updated` | *(none)* | `(admin: Address, config: FeeConfig)` | `governance_contract` |
| `ANCHOR_UPSERTED_EVENT` | `anchor_upserted` | `asset: Address` | `(old_anchor: Option<Address>, anchor: Address)` | `governance_contract` |
| `ANCHOR_REMOVED_EVENT` | `anchor_removed` | `asset: Address` | `()` | `governance_contract` |

### Settlement-only topics

| Registry constant | `topic[0]` | Indexed keys (`topic[1..]`) | Data payload shape | Emitting contract |
| --- | --- | --- | --- | --- |
| `GOVERNANCE_UPDATED_EVENT` | `governance_updated` | *(none)* | `(actor: Address, new_governance: Address)` | `settlement_contract` |
| `MERCHANT_REGISTERED_EVENT` | `merchant_registered` | `merchant: Address` | `actor: Address` | `settlement_contract` |
| `MERCHANT_CONSENT_EVENT` | `merchant_consent` | `merchant: Address` | `()` | `settlement_contract` |
| `MERCHANT_UNREGISTERED_EVENT` | `merchant_unregistered` | `merchant: Address` | `actor: Address` | `settlement_contract` |
| `SETTLEMENT_RULE_UPDATED_EVENT` | `settlement_rule_updated` | `merchant: Address` | `(actor: Address, previous_rule: Option<SettlementRule>, new_rule: SettlementRule)` | `settlement_contract` |
| `SETTLEMENT_RULE_CLEARED_EVENT` | `settlement_rule_cleared` | `merchant: Address` | `(actor: Address, removed_rule: SettlementRule, fallback_rule: SettlementRule)` | `settlement_contract` |
| `DEFAULT_RULE_UPDATED_EVENT` | `default_rule_updated` | *(none)* | `(actor: Address, previous_rule: Option<SettlementRule>, new_rule: SettlementRule)` | `settlement_contract` |
| `BOOTSTRAP_FALLBACK_EVENT` | `bootstrap_fallback` | *(none)* | `BOOTSTRAP_DEFAULT_RULE: SettlementRule` | `settlement_contract` |
| `PAYMENT_STORED_EVENT` | `payment_stored` | `merchant: Address`, `reference: BytesN<32>` | `record: PaymentRecord` | `settlement_contract` |
| `PAYMENTS_PRUNED_EVENT` | `payments_pruned` | `merchant: Address` | `(admin: Address, removed_count: u32)` | `settlement_contract` |
| `PAYMENT_PRUNED_EVENT` | `payment_pruned` | `merchant: Address`, `reference: BytesN<32>` | `(merchant: Address, reference: BytesN<32>)` | `settlement_contract` |
| `OP_SCHEDULED_EVENT` | `op_scheduled` | `op_hash: BytesN<32>` | `(caller: Address, execute_at: u64)` | `settlement_contract` |
| `OP_EXECUTED_EVENT` | `op_executed` | `op_hash: BytesN<32>` | `()` | `settlement_contract` |
| `OP_CANCELLED_EVENT` | `op_cancelled` | `op_hash: BytesN<32>` *(single `cancel`)* / *(none for `cancel_all`)* | `caller: Address` *(single `cancel`)* / `(caller: Address, cancelled_count: u32)` *(`cancel_all`)* | `settlement_contract` |

### `op_cancelled` single vs. batch payloads

- Single cancellation (`cancel`): topics `(Symbol("op_cancelled"), op_hash)` and data `caller: Address`.
- Batch cancellation (`cancel_all`): emitted once when `cancelled_count > 0` with topics `(Symbol("op_cancelled"),)` and data `(caller: Address, cancelled_count: u32)`.

### `payment_pruned` payload

`prune_payment` emits exactly one event per actually-removed record with
topics `(Symbol("payment_pruned"), merchant, reference)` and data
`(merchant, reference)`. Pruning a missing record is a no-op and emits
nothing, so an indexer never sees a prune that removed no state (issue #890).

### `threshold_changed` payload

`change_threshold` in **both** contracts publishes through the shared
`bettapay_common::events::emit_threshold_changed` helper, so the topic has a
single cross-contract shape:

- topics: `(Symbol("threshold_changed"),)`
- data: `(current_threshold, new_threshold)` — two `u32` values, no actor
  field.

Settlement previously prefixed the caller address, which made indexers decode
the same topic differently depending on the emitting contract. Keep both call
sites on the helper so the arity and types cannot drift apart again.

### `paused` and `unpaused` payloads

Both contracts publish the same pause-event shapes through the shared helpers:

- `paused`: topics `(Symbol("paused"),)`, data `(Address admin, true, u32 reason)`.
- `unpaused`: topics `(Symbol("unpaused"),)`, data `(Address admin, false)`.

The pause reason is present only on `paused`; `unpaused` intentionally has one
fewer data field.

## Stability and changes

`settlement_contract/src/tests/event_topic_registry_tests.rs` pins the complete
ordered topic set in `ALL_EVENT_TOPICS` and checks emitted `topic[0]` values
against that registry. The settlement conformity tests and
`governance_contract/src/anchor_event_tests.rs` also assert event names against
their exact registry constants. Additions require an intentional registry,
test, and documentation update. Existing topic names and payloads are not
renamed by this convention.
