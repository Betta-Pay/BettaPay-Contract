#!/usr/bin/env bash
# Check the README API tables for signatures and errors known to be stale.
# Backticks in the single-quoted patterns are literal Markdown.
# shellcheck disable=SC2016

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"
README_DOC="${README_DOC:-${ROOT_DIR}/README.md}"

if [[ ! -f "$README_DOC" ]]; then
  echo "README API docs check failed: missing $README_DOC" >&2
  exit 1
fi

API_TABLES="$(sed -n '/#### Settlement API Table/,/^---$/p; /#### Governance API Table/,/^---$/p' "$README_DOC")"
SETTLEMENT_TABLE="$(sed -n '/#### Settlement API Table/,/^---$/p' "$README_DOC")"
GOVERNANCE_TABLE="$(sed -n '/#### Governance API Table/,/^---$/p' "$README_DOC")"

if grep -E 'InvalidAddress|InvalidAmount|`init`[[:space:]]*\|[[:space:]]*`admin: Address`|`transfer_admin`[[:space:]]*\|[[:space:]]*`(_caller: Address|new_admin: Address)' <<<"$API_TABLES" >/dev/null; then
  echo "README API docs check failed: stale API signature or error name found" >&2
  exit 1
fi

check_method_names() {
  local table_name="$1"
  local table="$2"
  shift 2
  local source_methods documented_methods missing stale

  source_methods="$(sed -nE 's/^[[:space:]]*pub fn ([A-Za-z0-9_]+)[[:space:]]*\(.*/\1/p' "$@" | sort -u)"
  documented_methods="$(sed -nE 's/^[[:space:]]*\|[[:space:]]*`([A-Za-z0-9_]+)`[[:space:]]*\|.*/\1/p' <<<"$table" | sort -u)"
  missing="$(comm -23 <(printf '%s\n' "$source_methods") <(printf '%s\n' "$documented_methods"))"
  stale="$(comm -13 <(printf '%s\n' "$source_methods") <(printf '%s\n' "$documented_methods"))"

  if [[ -n "$missing" || -n "$stale" ]]; then
    echo "README API docs check failed: $table_name method names do not match Rust entry points" >&2
    [[ -z "$missing" ]] || printf 'Missing methods:\n%s\n' "$missing" >&2
    [[ -z "$stale" ]] || printf 'Stale methods:\n%s\n' "$stale" >&2
    exit 1
  fi
}

check_error_names() {
  local table_name="$1"
  local table="$2"
  local error_source="$3"
  local documented_errors valid_errors error

  documented_errors="$(awk -F'|' '/^[[:space:]]*\|[[:space:]]*`[a-z]/ { print $6 }' <<<"$table" |
    grep -oE '`[A-Z][A-Za-z0-9_]*`' | tr -d '`' | sort -u || true)"
  valid_errors="$(sed -nE 's/^[[:space:]]*([A-Z][A-Za-z0-9_]*)[[:space:]]*=[[:space:]]*[0-9]+,.*/\1/p' "$error_source")"

  while IFS= read -r error; do
    [[ -z "$error" ]] && continue
    if ! grep -Fxq "$error" <<<"$valid_errors"; then
      echo "README API docs check failed: $table_name lists unknown error $error" >&2
      exit 1
    fi
  done <<<"$documented_errors"
}

check_method_names "Settlement" "$SETTLEMENT_TABLE" \
  "$ROOT_DIR/settlement_contract/src/admin.rs" \
  "$ROOT_DIR/settlement_contract/src/merchant.rs" \
  "$ROOT_DIR/settlement_contract/src/settlement.rs" \
  "$ROOT_DIR/settlement_contract/src/payments.rs"
check_method_names "Governance" "$GOVERNANCE_TABLE" "$ROOT_DIR/governance_contract/src/lib.rs"
check_error_names "Settlement" "$SETTLEMENT_TABLE" "$ROOT_DIR/settlement_contract/src/errors.rs"
check_error_names "Governance" "$GOVERNANCE_TABLE" "$ROOT_DIR/governance_contract/src/lib.rs"

required_rows=(
  '| `supports_interface` | `version: u32`'
  '| `version` | None | `u32`'
  '| `get_capabilities` | None | `Map<Symbol, bool>`'
  '| `init` | `deployer: Address`, `admins: Vec<Address>`, `threshold: u32`, `governance: Address`, `recovery_address: Address`'
  '| `update_governance` | `signers: Vec<Address>`, `new_governance: Address`'
  '| `transfer_admin` | `signers: Vec<Address>`, `new_admins: Vec<Address>`, `new_threshold: u32`'
  '| `change_threshold` | `signers: Vec<Address>`, `new_threshold: u32`'
  '| `pause` | `signers: Vec<Address>`, `reason: u32`'
  '| `schedule` | `signers: Vec<Address>`, `operation: Operation`, `execute_in: u64` | `()` | Stored Admin multisig threshold | `Paused`, `Unauthorized`, `ExecutionNotReady`, `ExecutionDelayTooLong`, `PayloadTooLarge`, `InvalidThreshold`, `InvalidSettlementDelay`'
  '| `get_payments` | `merchant: Address`, `refs: Vec<BytesN<32>>`, `cursor: u32`, `signers: Vec<Address>`'
  '| `init` | `deployer: Address`, `admins: Vec<Address>`, `threshold: u32`, `recovery_address: Address`'
  '| `upsert_anchor` | `signers: Vec<Address>`, `asset: Address`, `anchor: Address` | `()` | Stored Admin multisig, not paused | `NotInitialized`, `Paused`, `Unauthorized`, `InvalidAdmin`'
  '| `transfer_admin` | `signers: Vec<Address>`, `new_admins: Vec<Address>`, `new_threshold: u32`'
  '| `change_threshold` | `signers: Vec<Address>`, `new_threshold: u32`'
)

for row in "${required_rows[@]}"; do
  if ! grep -Fq "$row" <<<"$API_TABLES"; then
    echo "README API docs check failed: missing current API row: $row" >&2
    exit 1
  fi
done

echo "README API docs match the current public signatures and stale-token check."
