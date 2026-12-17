#!/usr/bin/env bash
# BettaPay — Emergency pause / unpause for incident response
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
REASON=""
DRY_RUN=0

usage() {
  local code="${1:-0}"
  local out=1
  [ "$code" -eq 0 ] || out=2
  cat >&"$out" <<EOF
Usage: $(basename "$0") --contract <governance|settlement|both> --action <pause|unpause> [OPTIONS]

Options:
  --contract NAME             Contract(s) to act on (required)
  --action NAME               pause or unpause (required)
  --reason CODE               Numeric reason code, required to pause. Only the
                              settlement contract records it on-chain.
  --dry-run                   Print the commands without sending anything
  --settlement-id ID          Default: \$SETTLEMENT_CONTRACT_ID
  --governance-id ID          Default: \$GOVERNANCE_CONTRACT_ID
  -s, --source IDENTITY       Admin identity (default: \$SOROBAN_SOURCE)
  -r, --rpc-url URL           Default: \$SOROBAN_RPC_URL
  -p, --network-passphrase P  Default: \$SOROBAN_NETWORK_PASSPHRASE
  -h, --help                  Show this help message and exit

The source identity is passed as the only signer, so this works when the admin
threshold is 1. Network settings default to testnet.
EOF
  exit "$code"
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --contract)
      require_arg "$1" "$#"; CONTRACT="$2"; shift 2 ;;
    --action)
      require_arg "$1" "$#"; ACTION="$2"; shift 2 ;;
    --reason)
      require_arg "$1" "$#"; REASON="$2"; shift 2 ;;
    --dry-run)
      DRY_RUN=1; shift ;;
    --settlement-id)
      require_arg "$1" "$#"; SETTLEMENT_CONTRACT_ID="$2"; shift 2 ;;
    --governance-id)
      require_arg "$1" "$#"; GOVERNANCE_CONTRACT_ID="$2"; shift 2 ;;
    -s|--source)
      require_arg "$1" "$#"; SOROBAN_SOURCE="$2"; shift 2 ;;
    -r|--rpc-url)
      require_arg "$1" "$#"; SOROBAN_RPC_URL="$2"; shift 2 ;;
    -p|--network-passphrase)
      require_arg "$1" "$#"; SOROBAN_NETWORK_PASSPHRASE="$2"; shift 2 ;;
    -h|--help)
      usage ;;
    *)
      log_error "Unknown option: $1"
      usage 2 ;;
  esac
done

case "$CONTRACT" in
  governance) TARGETS=(governance) ;;
  settlement) TARGETS=(settlement) ;;
  both) TARGETS=(settlement governance) ;;
  *) log_error "--contract must be governance, settlement or both."; usage 2 ;;
esac
case "$ACTION" in
  pause|unpause) ;;
  *) log_error "--action must be pause or unpause."; usage 2 ;;
esac

if [ "$ACTION" = "pause" ]; then
  MAX_REASON="$(read_rust_u32 "$ROOT_DIR/bettapay_common/src/constants.rs" MAX_PAUSE_REASON)"
  assert_non_empty "$MAX_REASON" "MAX_PAUSE_REASON"
  assert_non_empty "$REASON" "--reason"
  assert_reason_code "$REASON" "$MAX_REASON"
  REASON=$((10#$REASON))
elif [ -n "$REASON" ]; then
  log_warn "--reason is ignored on unpause; the contracts take no reason there."
fi

contract_id() {
  if [ "$1" = "settlement" ]; then
    echo "$SETTLEMENT_CONTRACT_ID"
  else
    echo "$GOVERNANCE_CONTRACT_ID"
  fi
}

# Check every ID before sending anything.
for name in "${TARGETS[@]}"; do
  assert_contract_id "$(contract_id "$name")" "$name contract ID"
done

if [ "$DRY_RUN" -eq 1 ]; then
  SIGNER="<address of $SOROBAN_SOURCE>"
else
  assert_command "$SOROBAN"
  SIGNER="$("$SOROBAN" keys address "$SOROBAN_SOURCE")"
  assert_stellar_address "$SIGNER" "Signer Address"
fi

run_action() {
  local name="$1"
  local cmd=("$SOROBAN" contract invoke
    --id "$(contract_id "$name")"
    --source-account "$SOROBAN_SOURCE"
    --rpc-url "$SOROBAN_RPC_URL"
    --network-passphrase "$SOROBAN_NETWORK_PASSPHRASE"
    -- "$ACTION" --signers "[\"$SIGNER\"]")
  if [ "$ACTION" = "pause" ] && [ "$name" = "settlement" ]; then
    cmd+=(--reason "$REASON")
  fi
  if [ "$DRY_RUN" -eq 1 ]; then
    printf '[dry-run]'
    printf ' %q' "${cmd[@]}"
    printf '\n'
    return 0
  fi
  "${cmd[@]}"
}

log_info "$ACTION on: ${TARGETS[*]} (RPC $SOROBAN_RPC_URL)"

# A failure on one contract must not stop the other from being handled.
FAILED=0
for name in "${TARGETS[@]}"; do
  if run_action "$name"; then
    [ "$DRY_RUN" -eq 1 ] || log_success "$name: $ACTION done."
  else
    log_error "$name: $ACTION failed."
    FAILED=1
  fi
done
exit "$FAILED"
