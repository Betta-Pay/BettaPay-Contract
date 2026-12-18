# Entrypoint authorization matrix

Audit of `require_auth` placement across every `pub fn` entrypoint of
`GovernanceContract` and `SettlementContract` (issue #1286). For each
state-mutating entrypoint it records what authenticates the caller and whether
that check runs before any state change.

Legend:

- **Admin multisig**: `assert_admin_and_not_paused` or `verify_admin_auth`
  (`signers` must reach the stored threshold; each signer calls `require_auth`).
- **Pre-auth**: input or timelock validation that runs before the auth check,
  with no state written until the check passes.
- **Permissionless by design**: no caller auth, because the action was already
  authenticated earlier and is gated by a delay.
- **View**: no persistent state change. A few views only extend a TTL.

## GovernanceContract (`governance_contract/src/lib.rs`)

| Entrypoint | Mutates | Authorization |
| --- | --- | --- |
| `init` | yes | `deployer.require_auth()`; `AlreadyInitialized` is checked first and writes nothing |
| `upgrade` | yes | Admin multisig (`verify_admin_auth`) |
| `migrate` | yes | Admin multisig |
| `transfer_admin` | yes | Admin multisig |
| `change_threshold` | yes | Admin multisig |
| `pause` / `unpause` | yes | Admin multisig |
| `update_recovery_address` | yes | Admin multisig |
| `initiate_recovery` | yes | `recovery_address.require_auth()` before any write |
| `cancel_recovery` | yes | `initiated_by.require_auth()`, or admin multisig |
| `execute_recovery` | yes | Permissionless by design: only succeeds after the `initiate_recovery` delay has elapsed; the target was fixed by the authenticated initiator |
| `update_system_param` / `set_system_param` | yes | Admin multisig (`set_system_param` forwards to `update_system_param`) |
| `remove_system_param` | yes | Admin multisig, not paused |
| `set_fee_config` | yes | Admin multisig, not paused |
| `upsert_anchor` / `remove_anchor` | yes | Admin multisig, not paused |
| `supports_interface`, `version`, `is_initialized`, `get_deployer`, `get_admin`, `get_threshold`, `get_recovery_address`, `is_paused`, `get_system_param`, `get_fee_config`, `get_anchor` | no | View (some only bump TTL) |

## SettlementContract (`settlement_contract/src/{admin,merchant,payments,settlement}.rs`)

| Entrypoint | Mutates | Authorization |
| --- | --- | --- |
| `init` | yes | `deployer.require_auth()`; `AlreadyInitialized` is checked first |
| `update_governance` | yes | Admin multisig, not paused |
| `update_recovery_address` | yes | Admin multisig |
| `transfer_admin` | yes | Admin multisig |
| `change_threshold` | yes | Admin multisig |
| `upgrade` / `migrate` | yes | Admin multisig |
| `pause` / `unpause` | yes | Admin multisig |
| `initiate_recovery` | yes | `recovery_address.require_auth()` |
| `cancel_recovery` | yes | `initiated_by.require_auth()`, or admin multisig |
| `execute_recovery` | yes | Permissionless by design: only after the recovery delay |
| `schedule` | yes | Admin multisig, not paused; delay bounds are validated before the slot is written |
| `execute` | yes | Permissionless by design: the exact operation XDR must have been scheduled by an admin multisig, the timelock must have elapsed, and no recovery may be pending (`validate_scheduled_execution`) |
| `cancel` / `cancel_all` | yes | Admin multisig, not paused |
| `register_merchant` | yes | Admin multisig, plus `merchant.require_auth()` for consent |
| `unregister_merchant` | yes | Admin multisig, not paused |
| `set_settlement_rule` / `clear_settlement_rule` / `set_default_rule` | yes | Admin multisig, not paused |
| `store_payment_reference` | yes | `merchant.require_auth()`; the zero-reference and pause checks run first and write nothing |
| `prune_payment` / `prune_payments` | yes | Admin multisig, not paused |
| `get_payment_reference`, `get_payments`, `get_payment_count` | TTL only | Merchant `require_auth()`, or admin multisig (`assert_read_authorized`) |
| `supports_interface`, `version`, `get_capabilities`, `is_initialized`, `get_deployer`, `get_admin`, `get_threshold`, `get_governance`, `get_recovery_address`, `is_paused`, `get_pending_operation_count`, `dry_run`, `calculate_fee_split`, `is_merchant_registered`, `get_default_rule`, `get_settlement_rule`, `get_settlement_rule_no_bump`, `get_effective_rule`, `get_rule_provenance` | no | View |

## Result

- Every state-mutating entrypoint is either authenticated before it writes, or
  is a deliberately permissionless step (`execute_recovery`, `execute`) whose
  effect was authenticated earlier and is gated by a delay.
- No unauthenticated entrypoint changes state outside those two.
- Re-run this review when an entrypoint is added: list `pub fn` in the four
  files above and confirm each one appears in the tables.
