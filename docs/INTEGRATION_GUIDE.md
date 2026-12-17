# Backend and indexer integration guide

This guide is for backend services and indexers that call
`settlement_contract` and decode its events. Every signature below is taken
from the Rust source; when in doubt the source wins, and the interface parity
check (`scripts/check_interface_parity.sh`) keeps the two contracts' shared
entry points aligned.

Related references:

- [event-topics.md](event-topics.md): the full topic registry for both contracts.
- [ERROR_CODE_REGISTRY.md](ERROR_CODE_REGISTRY.md): every error code.
- [contract-limits.md](contract-limits.md): caps and bounds.
- [bootstrap-fallback.md](bootstrap-fallback.md): what happens before fees are configured.

## Names used by integrators

Backend tickets often use generic names. They map to the contract like this:

| Generic name | Contract entry point or field |
| --- | --- |
| `record_payment` | `store_payment_reference` |
| `settle_payment` | No entry point. Settlement is off chain; see [Settlement](#settlement). |
| `get_payments_page` | `get_payments`, which returns a `PaymentsPage` |
| `get_capabilities` | `get_capabilities` |

Call the contract by its real names. The generic names are not exported and
an invoke with them fails.

## Types

All structs are `#[contracttype]`, so on the wire they are an `ScMap` keyed by
the field name as a `Symbol`. Amounts are `i128` in the asset's smallest unit.
Fee rates are basis points (`u32`, 100 = 1%).

### `FeeSplit`

Returned by `store_payment_reference` and `calculate_fee_split`.

| Field | Type | Meaning |
| --- | --- | --- |
| `gross_amount` | `i128` | The `amount` passed in |
| `platform_fee_amount` | `i128` | Platform share |
| `network_fee_amount` | `i128` | Network share |
| `merchant_payout_amount` | `i128` | Gross minus both fees |

### `PaymentRecord`

Stored per `(merchant, reference)` and carried in the `payment_stored` event.

| Field | Type | Meaning |
| --- | --- | --- |
| `merchant` | `Address` | Owner of the record |
| `amount` | `i128` | Gross amount |
| `platform_fee_amount` | `i128` | Platform fee at the time of storage |
| `network_fee_amount` | `i128` | Network fee at the time of storage |
| `merchant_payout_amount` | `i128` | Net payout |
| `platform_fee_bps` | `u32` | Rate snapshot |
| `network_fee_bps` | `u32` | Rate snapshot |
| `ledger` | `u32` | Ledger sequence when stored |
| `settlement_delay_ledger` | `u32` | Ledgers to wait before settling |
| `auto_settle` | `bool` | Whether automated settlement may pick it up |
| `version` | `u32` | Record schema version (0 for records written before the field existed) |

Fees are snapshotted when the payment is stored. A later rule change does not
alter existing records.

### `PaymentsPage`

| Field | Type | Meaning |
| --- | --- | --- |
| `records` | `Vec<PaymentRecord>` | Records found, in the order of the `refs` you sent |
| `next_cursor` | `Option<u32>` | Set when your page was full; `None` when it was not |

### `SettlementRule`

| Field | Type |
| --- | --- |
| `platform_fee_bps` | `u32` |
| `network_fee_bps` | `u32` |
| `settlement_delay_ledger` | `u32` |
| `auto_settle` | `bool` |

## Entry points

### `store_payment_reference` (record a payment)

```rust
pub fn store_payment_reference(
    env: Env,
    merchant: Address,
    reference: BytesN<32>,
    amount: i128,
) -> FeeSplit
```

- **Auth:** the merchant must authorize the call.
- **Reference:** exactly 32 bytes and not all zeros. A common choice is the
  sha256 of your internal payment ID. References are scoped per merchant, so
  two merchants can use the same bytes.
- **Effect:** looks up the effective rule (merchant rule, then default rule,
  then governance ceilings, then the bootstrap rule), computes the split,
  stores a `PaymentRecord` and emits `payment_stored`.
- **Errors:**

  | Code | Error | When |
  | --- | --- | --- |
  | 5 | `Paused` | Contract is paused |
  | 302 | `MerchantMissing` | Merchant is not registered |
  | 303 | `DuplicatePaymentReference` | The reference already exists for this merchant |
  | 307 | `InvalidPaymentReference` | The reference is all zeros |
  | 310 | `AmountOverflow` | Fee math would overflow `i128` |
  | 313 | `AmountTooSmall` | `amount` is below the minimum (the governance `min_payment` system parameter, or `MIN_PAYMENT_AMOUNT` = 100 when unset) |
  | 321 | `MaxPaymentsReached` | The merchant already has `MAX_PAYMENTS_PER_MERCHANT` (10,000) records |

Treat `DuplicatePaymentReference` as success when retrying the same payment:
it means the first attempt landed. Simulate first to learn the `FeeSplit`
without paying for a failed write.

### `calculate_fee_split` (preview)

```rust
pub fn calculate_fee_split(env: Env, merchant: Address, amount: i128) -> FeeSplit
```

No auth and no storage writes. Same rule lookup as
`store_payment_reference`. Fails with `MerchantMissing` or `AmountTooSmall`.

### `get_payment_reference` (read one)

```rust
pub fn get_payment_reference(
    env: Env,
    merchant: Address,
    reference: BytesN<32>,
    signers: Vec<Address>,
) -> Option<PaymentRecord>
```

### `get_payments` (read a page)

```rust
pub fn get_payments(
    env: Env,
    merchant: Address,
    refs: Vec<BytesN<32>>,
    cursor: u32,
    signers: Vec<Address>,
) -> PaymentsPage
```

### `get_payment_count`

```rust
pub fn get_payment_count(env: Env, merchant: Address, signers: Vec<Address>) -> u32
```

**Read auth for all three:** pass an empty `signers` vector to read as the
merchant (the merchant must authorize), or a vector of at least `threshold`
admins to read as an admin. Anyone else is rejected, so these reads need a
signed transaction or an authorized simulation.

Reads fail with `PaymentOrphaned` (315) once the merchant has been
unregistered.

**Pagination:** Soroban cannot list storage keys, so the contract cannot list
a merchant's payments for you. Your indexer must keep the references it sees
in `payment_stored` events and ask for them:

1. Split your reference list into chunks of at most `MAX_PAYMENTS_BATCH`
   (100). A larger `refs` fails with `BatchTooLarge` (314).
2. Call `get_payments` with the first chunk and `cursor = 0`.
3. If `next_cursor` is `Some(n)`, send the next chunk with `cursor = n`.
   `None` means the chunk you sent was shorter than 100 and you are done.
4. References that do not exist, for example pruned ones, are skipped, so
   `records` can be shorter than `refs`.

Each read also extends the TTL of the records it returns.

### `get_capabilities`

```rust
pub fn get_capabilities(env: Env) -> Map<Symbol, bool>
```

No auth, no storage access. Returns every feature this build supports with
the value `true`. A missing key means the feature is not supported. Current
flags (`CAPABILITY_FLAGS`):

`timelock`, `multisig_admin`, `admin_recovery`, `pause`, `wasm_upgrade`,
`schema_migration`, `merchant_rules`, `default_rule`,
`governance_fee_ceiling`, `fee_split_preview`, `batch_payment_read`,
`payment_pruning`.

Call it once at startup and gate optional features on it. For interface
compatibility use `supports_interface(version: u32) -> bool` (current
version `1`) and `version() -> u32` for the schema version.

### Other reads a backend usually needs

| Entry point | Returns |
| --- | --- |
| `is_merchant_registered(merchant: Address)` | `bool` |
| `get_effective_rule(merchant: Address)` | The rule that would apply now |
| `get_rule_provenance(merchant: Address)` | `EffectiveRule`: the rule plus where it came from (`Merchant`, `Default`, `Governance` or `Bootstrap`) |
| `is_paused()` | `bool` |

## Settlement

The contract records payments and their fee split. It does not move funds and
has no `settle_payment` entry point. Settlement is done by the backend:

1. A payment is eligible once the current ledger sequence is at least
   `record.ledger + record.settlement_delay_ledger`.
2. Records with `auto_settle = true` may be picked up by an automated
   settlement job. Records with `auto_settle = false` wait for a manual or
   external trigger.
3. Pay out using the amounts stored on the record (`merchant_payout_amount`,
   `platform_fee_amount`, `network_fee_amount`), never by recomputing with
   the current rule.
4. After settling, the backend may ask an admin to remove the record with
   `prune_payment(signers, merchant, reference)` or, in bulk,
   `prune_payments(signers, merchant, refs) -> u32` (at most 100 refs).
   Pruning frees the merchant's record quota.

## Event decoding

Every event has the event name as a `Symbol` in `topic[0]`. Filter on that
value and decode the rest by the schema below. The complete list is in
[event-topics.md](event-topics.md) and in `ALL_EVENT_TOPICS` in
`bettapay_common::events`.

| Event | Topics | Data |
| --- | --- | --- |
| `payment_stored` | `("payment_stored", merchant: Address, reference: BytesN<32>)` | `PaymentRecord` |
| `payment_pruned` | `("payment_pruned", merchant: Address, reference: BytesN<32>)` | `(merchant: Address, reference: BytesN<32>)` |
| `payments_pruned` | `("payments_pruned", merchant: Address)` | `(admin: Address, removed_count: u32)` |
| `bootstrap_fallback` | `("bootstrap_fallback",)` | `SettlementRule` (the bootstrap rule) |
| `merchant_registered` | `("merchant_registered", merchant: Address)` | `admin: Address` |
| `merchant_consent` | `("merchant_consent", merchant: Address)` | `()` |
| `paused` | `("paused",)` | `(admin: Address, true, reason: u32)` |
| `unpaused` | `("unpaused",)` | `(admin: Address, false)` |
| `initialized` | `("initialized",)` | `primary_admin: Address` |

Notes for indexers:

- `payment_stored` carries the full record, including the fee split, so an
  indexer does not need a follow up read.
- A `bootstrap_fallback` event in the same transaction as `payment_stored`
  means no fee configuration was found and the compiled in defaults were
  used. Alert on it in production.
- `payment_pruned` is only emitted when a record was actually removed.
- `paused` and `unpaused` have different tuple lengths. Decode each with its
  own schema.
- Use `bash scripts/export_events.sh --contract-id <ID>` to pull and decode a
  ledger range as JSON or CSV when backfilling.

## Error handling

Contract errors surface as `Error(Contract, #code)`. Look the code up in
[ERROR_CODE_REGISTRY.md](ERROR_CODE_REGISTRY.md). Shared codes (below 300)
mean the same thing in both contracts; settlement specific codes start at
300. Auth failures from the host (a missing signature) are not contract
errors and show up as `Error(Auth, ...)`.
