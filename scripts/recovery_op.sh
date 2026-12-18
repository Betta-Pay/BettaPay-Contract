#!/usr/bin/env bash
# BettaPay — Recovery helper (governance or settlement contract)
#
# Initiates, executes or cancels an admin recovery and prints the timelock
# delay clearly. The contracts enforce the delay; this script only reports it
# and validates inputs before anything is sent. Use --dry-run to print the
# command without sending a transaction.
#
# Usage:
#   bash scripts/recovery_op.sh --contract governance --action initiate --new-admin G... [options]
#   bash scripts/recovery_op.sh --contract settlement --action execute --initiated-at EPOCH [options]
#   bash scripts/recovery_op.sh --contract governance --action cancel [--signer G...] [options]
#
# Options:
#   --contract NAME            governance or settlement (required).
#   --action NAME              initiate, execute or cancel (required).
#   --new-admin ADDRESS        New admin address (initiate only).
#   --signer ADDRESS           Admin signer for cancel, repeatable. Default: the --source identity.
#   --initiated-at EPOCH       Unix time recovery was initiated; used to print the
#                              remaining delay for execute and cancel.
#   --governance-id ID         Default: $GOVERNANCE_CONTRACT_ID.
#   --settlement-id ID         Default: $SETTLEMENT_CONTRACT_ID.
#   -s, --source IDENTITY      Identity that signs (default: $SOROBAN_SOURCE).
#   -r, --rpc-url URL          Default: $SOROBAN_RPC_URL.
#   -p, --network-passphrase P Default: $SOROBAN_NETWORK_PASSPHRASE.
#   --dry-run                  Print the command, send nothing.
#   -h, --help                 Show this help.
#
# initiate must be signed by the recovery address. execute can be sent by anyone
# once the delay has passed. cancel is signed by the initiator or the admins.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source "${SCRIPT_DIR}/lib/common.sh"
ROOT_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"

: "${SOROBAN:=soroban}"
: "${SOROBAN_RPC_URL:=https://soroban-testnet.stellar.org}"
: "${SOROBAN_NETWORK_PASSPHRASE:=Test SDF Network ; September 2015}"
: "${SOROBAN_SOURCE:=bettapay-admin}"
: "${SETTLEMENT_CONTRACT_ID:=}"
: "${GOVERNANCE_CONTRACT_ID:=}"

CONTRACT=""
ACTION=""
NEW_ADMIN=""
INITIATED_AT=""
SIGNERS=()
DRY_RUN=0

usage() {
  local code="${1:-0}"
  if [ "$code" -eq 0 ]; then
    sed -n '3,31p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
  else
    sed -n '3,31p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//' >&2
  fi
  exit "$code"
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --contract) require_arg "$1" "$#"; CONTRACT="$2"; shift 2 ;;
    --action) require_arg "$1" "$#"; ACTION="$2"; shift 2 ;;
    --new-admin) require_arg "$1" "$#"; NEW_ADMIN="$2"; shift 2 ;;
    --signer) require_arg "$1" "$#"; SIGNERS+=("$2"); shift 2 ;;
    --initiated-at) require_arg "$1" "$#"; INITIATED_AT="$2"; shift 2 ;;
    --governance-id) require_arg "$1" "$#"; GOVERNANCE_CONTRACT_ID="$2"; shift 2 ;;
    --settlement-id) require_arg "$1" "$#"; SETTLEMENT_CONTRACT_ID="$2"; shift 2 ;;
    -s|--source) require_arg "$1" "$#"; SOROBAN_SOURCE="$2"; shift 2 ;;
    -r|--rpc-url) require_arg "$1" "$#"; SOROBAN_RPC_URL="$2"; shift 2 ;;
    -p|--network-passphrase) require_arg "$1" "$#"; SOROBAN_NETWORK_PASSPHRASE="$2"; shift 2 ;;
    --dry-run) DRY_RUN=1; shift ;;
    -h|--help) usage ;;
    *) log_error "Unknown option: $1"; usage 2 ;;
  esac
done

case "$CONTRACT" in
  governance) CONTRACT_ID="$GOVERNANCE_CONTRACT_ID" ;;
  settlement) CONTRACT_ID="$SETTLEMENT_CONTRACT_ID" ;;
  *) log_error "--contract must be governance or settlement."; usage 2 ;;
esac
case "$ACTION" in
  initiate|execute|cancel) ;;
  *) log_error "--action must be initiate, execute or cancel."; usage 2 ;;
esac
assert_contract_id "$CONTRACT_ID" "$CONTRACT contract ID"

if [ "$ACTION" = "initiate" ]; then
  assert_stellar_address "$NEW_ADMIN" "--new-admin"
elif [ -n "$NEW_ADMIN" ]; then
  log_warn "--new-admin is ignored for $ACTION."
fi
if [ -n "$INITIATED_AT" ] && [[ ! "$INITIATED_AT" =~ ^[0-9]+$ ]]; then
  log_error "--initiated-at must be a unix timestamp in seconds (got '$INITIATED_AT')."
  exit 1
fi

# The delay comes from the shared constants so the script cannot drift.
DELAY="$(read_rust_u64_expr "$ROOT_DIR/bettapay_common/src/constants.rs" RECOVERY_DELAY_SECONDS)"
log_info "Recovery timelock delay: $(format_duration "$DELAY") ($DELAY seconds)."
if [ -n "$INITIATED_AT" ]; then
  READY_AT=$((10#$INITIATED_AT + DELAY))
  NOW="$(date +%s)"
  if [ "$NOW" -ge "$READY_AT" ]; then
    log_info "Delay elapsed: recovery can be executed now."
  else
    log_info "Remaining before execution: $(format_duration "$((READY_AT - NOW))") (ready at unix time $READY_AT)."
  fi
elif [ "$ACTION" = "initiate" ]; then
  log_info "Recovery can be executed $(format_duration "$DELAY") after initiation."
elif [ "$ACTION" = "execute" ]; then
  log_warn "Pass --initiated-at to see the remaining delay; the contract rejects execute until it has passed."
fi

if [ "$DRY_RUN" -eq 1 ]; then
  DEFAULT_SIGNER="<address of $SOROBAN_SOURCE>"
else
  assert_command "$SOROBAN"
  DEFAULT_SIGNER="$("$SOROBAN" keys address "$SOROBAN_SOURCE")"
  assert_stellar_address "$DEFAULT_SIGNER" "Signer Address"
fi

cmd=("$SOROBAN" contract invoke
  --id "$CONTRACT_ID"
  --source-account "$SOROBAN_SOURCE"
  --rpc-url "$SOROBAN_RPC_URL"
  --network-passphrase "$SOROBAN_NETWORK_PASSPHRASE"
  --)
case "$ACTION" in
  initiate) cmd+=(initiate_recovery --new_admin "$NEW_ADMIN") ;;
  execute) cmd+=(execute_recovery) ;;
  cancel)
    [ "${#SIGNERS[@]}" -gt 0 ] || SIGNERS=("$DEFAULT_SIGNER")
    for s in "${SIGNERS[@]}"; do
      [ "$DRY_RUN" -eq 1 ] && [ "$s" = "$DEFAULT_SIGNER" ] || assert_stellar_address "$s" "--signer"
    done
    SIGNERS_JSON="$(printf '"%s",' "${SIGNERS[@]}")"
    cmd+=(cancel_recovery --signers "[${SIGNERS_JSON%,}]")
    ;;
esac

if [ "$DRY_RUN" -eq 1 ]; then
  printf '[dry-run]'
  printf ' %q' "${cmd[@]}"
  printf '\n'
  exit 0
fi

"${cmd[@]}"
log_success "$CONTRACT recovery $ACTION submitted."
