#!/usr/bin/env bash
# BettaPay — Timelock operation helper (settlement contract)
#
# Schedules, executes or cancels a timelocked admin operation. The delay is
# checked against the contract's own minimum and maximum before anything is
# sent. Use --dry-run to print the commands without sending a transaction.
#
# Usage:
#   bash scripts/timelock_op.sh --action schedule --operation JSON --delay SECONDS [options]
#   bash scripts/timelock_op.sh --action execute  --operation JSON [options]
#   bash scripts/timelock_op.sh --action cancel   --operation JSON [options]
#
# Options:
#   --action NAME              schedule, execute or cancel (required).
#   --operation JSON           Operation argument as the Stellar CLI expects it (required).
#   --delay SECONDS            Timelock delay for schedule (default: minimum).
#   --signer ADDRESS           Admin signer, repeatable. Default: the --source identity.
#   --executor ADDRESS         Executor for execute. Default: the --source identity.
#   --settlement-id ID         Default: $SETTLEMENT_CONTRACT_ID.
#   -s, --source IDENTITY      Identity that signs (default: $SOROBAN_SOURCE).
#   -r, --rpc-url URL          Default: $SOROBAN_RPC_URL.
#   -p, --network-passphrase P Default: $SOROBAN_NETWORK_PASSPHRASE.
#   --dry-run                  Print the command, send nothing.
#   -h, --help                 Show this help.
#
# For a multisig admin set, run `schedule` or `cancel` with every signer listed
# via --signer and sign the transaction with each key before submitting.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source "${SCRIPT_DIR}/lib/common.sh"
ROOT_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"

: "${SOROBAN:=soroban}"
: "${SOROBAN_RPC_URL:=https://soroban-testnet.stellar.org}"
: "${SOROBAN_NETWORK_PASSPHRASE:=Test SDF Network ; September 2015}"
: "${SOROBAN_SOURCE:=bettapay-admin}"
: "${SETTLEMENT_CONTRACT_ID:=}"

ACTION=""
OPERATION=""
DELAY=""
EXECUTOR=""
SIGNERS=()
DRY_RUN=0

usage() {
  local code="${1:-0}"
  if [ "$code" -eq 0 ]; then
    sed -n '3,28p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
  else
    sed -n '3,28p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//' >&2
  fi
  exit "$code"
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --action) require_arg "$1" "$#"; ACTION="$2"; shift 2 ;;
    --operation) require_arg "$1" "$#"; OPERATION="$2"; shift 2 ;;
    --delay) require_arg "$1" "$#"; DELAY="$2"; shift 2 ;;
    --signer) require_arg "$1" "$#"; SIGNERS+=("$2"); shift 2 ;;
    --executor) require_arg "$1" "$#"; EXECUTOR="$2"; shift 2 ;;
    --settlement-id) require_arg "$1" "$#"; SETTLEMENT_CONTRACT_ID="$2"; shift 2 ;;
    -s|--source) require_arg "$1" "$#"; SOROBAN_SOURCE="$2"; shift 2 ;;
    -r|--rpc-url) require_arg "$1" "$#"; SOROBAN_RPC_URL="$2"; shift 2 ;;
    -p|--network-passphrase) require_arg "$1" "$#"; SOROBAN_NETWORK_PASSPHRASE="$2"; shift 2 ;;
    --dry-run) DRY_RUN=1; shift ;;
    -h|--help) usage ;;
    *) log_error "Unknown option: $1"; usage 2 ;;
  esac
done

case "$ACTION" in
  schedule|execute|cancel) ;;
  *) log_error "--action must be schedule, execute or cancel."; usage 2 ;;
esac
assert_non_empty "$OPERATION" "--operation"
assert_contract_id "$SETTLEMENT_CONTRACT_ID" "settlement contract ID"

# Delay bounds come from the contract source so the script cannot drift.
POLICY_RS="$ROOT_DIR/settlement_contract/src/policy.rs"
CONSTANTS_RS="$ROOT_DIR/bettapay_common/src/constants.rs"
MIN_DELAY="${MIN_TIMELOCK_DELAY_SECONDS:-$(read_rust_u64_expr "$POLICY_RS" DEFAULT_TIMELOCK_DELAY_SECONDS)}"
TTL_DAYS="$(sed -n 's/^pub const TTL_BUMP_LEDGERS: u32 = LEDGERS_PER_DAY \* \([0-9]*\);.*/\1/p' "$CONSTANTS_RS")"
MAX_DELAY="${MAX_TIMELOCK_DELAY_SECONDS:-$((TTL_DAYS * 24 * 60 * 60))}"

if [ "$ACTION" = "schedule" ]; then
  DELAY="${DELAY:-$MIN_DELAY}"
  if [[ ! "$DELAY" =~ ^[0-9]+$ ]]; then
    log_error "--delay must be a non-negative integer number of seconds (got '$DELAY')."
    exit 1
  fi
  if ((10#$DELAY < MIN_DELAY || 10#$DELAY > MAX_DELAY)); then
    log_error "--delay $DELAY is outside the allowed range $MIN_DELAY..$MAX_DELAY seconds."
    exit 1
  fi
  log_info "Timelock delay: $(format_duration "$((10#$DELAY))") (allowed $(format_duration "$MIN_DELAY") to $(format_duration "$MAX_DELAY"))."
elif [ -n "$DELAY" ]; then
  log_warn "--delay is ignored for $ACTION."
fi

if [ "$DRY_RUN" -eq 1 ]; then
  DEFAULT_SIGNER="<address of $SOROBAN_SOURCE>"
else
  assert_command "$SOROBAN"
  DEFAULT_SIGNER="$("$SOROBAN" keys address "$SOROBAN_SOURCE")"
  assert_stellar_address "$DEFAULT_SIGNER" "Signer Address"
fi

[ "${#SIGNERS[@]}" -gt 0 ] || SIGNERS=("$DEFAULT_SIGNER")
for s in "${SIGNERS[@]}"; do
  [ "$DRY_RUN" -eq 1 ] && [ "$s" = "$DEFAULT_SIGNER" ] || assert_stellar_address "$s" "--signer"
done
SIGNERS_JSON="$(printf '"%s",' "${SIGNERS[@]}")"
SIGNERS_JSON="[${SIGNERS_JSON%,}]"

cmd=("$SOROBAN" contract invoke
  --id "$SETTLEMENT_CONTRACT_ID"
  --source-account "$SOROBAN_SOURCE"
  --rpc-url "$SOROBAN_RPC_URL"
  --network-passphrase "$SOROBAN_NETWORK_PASSPHRASE"
  --)
case "$ACTION" in
  schedule) cmd+=(schedule --signers "$SIGNERS_JSON" --operation "$OPERATION" --execute_in "$((10#$DELAY))") ;;
  cancel) cmd+=(cancel --signers "$SIGNERS_JSON" --operation "$OPERATION") ;;
  execute) cmd+=(execute --executor "${EXECUTOR:-$DEFAULT_SIGNER}" --operation "$OPERATION") ;;
esac

if [ "$DRY_RUN" -eq 1 ]; then
  printf '[dry-run]'
  printf ' %q' "${cmd[@]}"
  printf '\n'
  exit 0
fi

"${cmd[@]}"
log_success "$ACTION submitted."
