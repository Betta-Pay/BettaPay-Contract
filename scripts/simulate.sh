#!/usr/bin/env bash
# BettaPay — Stellar Local Simulation Bootstrap Script
# Run from inside BettaPay-Contract/
set -euo pipefail

# Load shared helpers
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source "${SCRIPT_DIR}/lib/common.sh"

# ---- Configurable defaults ------------------------------------------------
: "${SOROBAN_RPC_URL:=https://soroban-testnet.stellar.org}"
: "${SOROBAN_NETWORK_PASSPHRASE:=Test SDF Network ; September 2015}"
: "${SOROBAN_SOURCE:=bettapay-sim}"
: "${FRIENDBOT_URL:=https://friendbot.stellar.org}"

PREFLIGHT_ID=""
CALL_ARGS=()

# ---- Argument parsing -----------------------------------------------------
usage() {
  local code="${1:-0}"
  local out=1
  [ "$code" -eq 0 ] || out=2
  cat >&"$out" <<EOF
Usage: $(basename "$0") [OPTIONS]
       $(basename "$0") [OPTIONS] --preflight CONTRACT_ID -- FUNCTION [--arg value]...

Run a local simulation bootstrap for BettaPay contracts on Stellar. The
bootstrap deploys and initializes contracts; --preflight only simulates one
call against RPC and submits nothing.

Options:
  -r, --rpc-url URL           Soroban RPC endpoint (default: \$SOROBAN_RPC_URL)
  -p, --network-passphrase    Network passphrase (default: \$SOROBAN_NETWORK_PASSPHRASE)
  -s, --source IDENTITY       Source identity name (default: \$SOROBAN_SOURCE)
  -f, --friendbot-url URL     Friendbot funding URL (default: \$FRIENDBOT_URL)
  -c, --config FILE           Load configuration from a file
      --preflight ID          Simulate a call on contract ID, print its
                              resource footprint and exit
  -h, --help                  Show this help message and exit

Environment variables SOROBAN_RPC_URL, SOROBAN_NETWORK_PASSPHRASE,
SOROBAN_SOURCE, and FRIENDBOT_URL can also be used to override defaults.
EOF
  exit "$code"
}

load_config() {
  local config_file="$1"
  if [ ! -f "$config_file" ]; then
    log_error "Config file '$config_file' not found."
    exit 1
  fi
  log_info "Loading configuration from '$config_file'"
  # shellcheck source=/dev/null
  source "$config_file"
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    -r|--rpc-url)
      require_arg "$1" "$#"; SOROBAN_RPC_URL="$2"; shift 2 ;;
    -p|--network-passphrase)
      require_arg "$1" "$#"; SOROBAN_NETWORK_PASSPHRASE="$2"; shift 2 ;;
    -s|--source)
      require_arg "$1" "$#"; SOROBAN_SOURCE="$2"; shift 2 ;;
    -f|--friendbot-url)
      require_arg "$1" "$#"; FRIENDBOT_URL="$2"; shift 2 ;;
    -c|--config)
      require_arg "$1" "$#"; load_config "$2"; shift 2 ;;
    --preflight)
      require_arg "$1" "$#"; PREFLIGHT_ID="$2"; shift 2 ;;
    --)
      shift; CALL_ARGS=("$@"); break ;;
    -h|--help)
      usage ;;
    *)
      log_error "Unknown option: $1"
      usage 2 ;;
  esac
done

# ---- Pre-flight simulation ------------------------------------------------
# simulateTransaction never submits, so no on-chain state changes.
preflight() {
  local xdr request response problem data summary

  assert_command soroban
  assert_command curl
  assert_command jq
  assert_contract_id "$PREFLIGHT_ID" "--preflight contract ID"
  if [ "${#CALL_ARGS[@]}" -eq 0 ]; then
    log_error "Give the function to simulate after '--'."
    exit 2
  fi

  if ! xdr="$(soroban contract invoke --build-only \
    --id "$PREFLIGHT_ID" \
    --source-account "$SOROBAN_SOURCE" \
    --rpc-url "$SOROBAN_RPC_URL" \
    --network-passphrase "$SOROBAN_NETWORK_PASSPHRASE" \
    -- "${CALL_ARGS[@]}")"; then
    log_error "Could not build the call. Check the identity, contract ID, function and arguments."
    exit 1
  fi

  request="$(jq -cn --arg tx "$xdr" \
    '{jsonrpc: "2.0", id: 1, method: "simulateTransaction", params: {transaction: $tx}}')"
  if ! response="$(curl --silent --show-error --max-time 30 \
    -H 'Content-Type: application/json' -d "$request" "$SOROBAN_RPC_URL")"; then
    log_error "Could not reach the RPC at $SOROBAN_RPC_URL."
    exit 1
  fi
  if [ -z "$response" ] || ! jq -e 'type == "object"' >/dev/null 2>&1 <<<"$response"; then
    log_error "RPC did not return a JSON object: ${response:0:200}"
    exit 1
  fi

  problem="$(jq -r '
    if .error then "RPC error \(.error.code): \(.error.message)"
    elif .result == null then "RPC response has no result."
    elif .result.error then "Simulation failed: \(.result.error)"
    else empty end' <<<"$response")"
  if [ -n "$problem" ]; then
    log_error "$problem"
    exit 1
  fi

  log_success "Simulation succeeded. Nothing was submitted."
  if jq -e '.result.restorePreamble' >/dev/null <<<"$response"; then
    log_warn "Archived ledger entries must be restored before this call can be sent."
  fi
  jq -r '
    "  Min resource fee: \(.result.minResourceFee // "unknown") stroops",
    "  Memory bytes:     \(.result.cost.memBytes // "not reported by this RPC")"' <<<"$response"

  data="$(jq -r '.result.transactionData // empty' <<<"$response")"
  if [ -n "$data" ] && summary="$(soroban xdr decode --type SorobanTransactionData \
    --input single-base64 --output json <<<"$data" 2>/dev/null | jq -r '.resources |
      "  CPU instructions: \(.instructions)",
      "  Read bytes:       \(.disk_read_bytes // .read_bytes)",
      "  Write bytes:      \(.write_bytes)",
      "  Ledger entries:   \(.footprint.read_only | length) read-only, \(.footprint.read_write | length) read-write"')"; then
    echo "$summary"
  else
    log_warn "Could not decode the resource footprint."
  fi
}

if [ -n "$PREFLIGHT_ID" ]; then
  preflight
  exit 0
fi
if [ "${#CALL_ARGS[@]}" -gt 0 ]; then
  log_error "Arguments after '--' need --preflight."
  usage 2
fi

# Ensure Soroban CLI is available
assert_command soroban

ROOT_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"
cd "$ROOT_DIR"

log_info "Initializing simulation with RPC URL: $SOROBAN_RPC_URL"
log_info "Source identity: $SOROBAN_SOURCE"

# Check and generate keys
if ! soroban keys address "$SOROBAN_SOURCE" >/dev/null 2>&1; then
  log_info "Identity '$SOROBAN_SOURCE' not found. Generating new keys and funding..."
  soroban keys generate "$SOROBAN_SOURCE" --fund >/dev/null
  log_success "Identity keys generated successfully."
else
  log_info "Using existing identity '$SOROBAN_SOURCE'."
fi

SOROBAN_SOURCE_ADDRESS="$(soroban keys address "$SOROBAN_SOURCE")"
assert_stellar_address "$SOROBAN_SOURCE_ADDRESS" "Source Address"
log_info "Source address: $SOROBAN_SOURCE_ADDRESS"

: "${RECOVERY_ADDRESS:=$SOROBAN_SOURCE_ADDRESS}"
assert_stellar_address "$RECOVERY_ADDRESS" "Recovery Address"
log_info "Recovery address: $RECOVERY_ADDRESS"

# Fund account via Friendbot
log_info "Checking friendbot funding status..."
curl --silent --fail --show-error "${FRIENDBOT_URL}?addr=${SOROBAN_SOURCE_ADDRESS}" >/dev/null || log_warn "Friendbot funding request skipped or failed (account may already be funded)."

# Build contracts
log_info "Building and optimizing settlement and governance contracts..."
make optimize
log_success "Optimized build completed successfully."

SETTLEMENT_WASM="$ROOT_DIR/target/optimized/settlement_contract_opt.wasm"
GOVERNANCE_WASM="$ROOT_DIR/target/optimized/governance_contract_opt.wasm"

assert_file_exists "$SETTLEMENT_WASM"
assert_file_exists "$GOVERNANCE_WASM"

mkdir -p "$ROOT_DIR/.soroban"

# Deploy settlement contract
log_info "Deploying Settlement contract..."
soroban contract deploy \
  --wasm "$SETTLEMENT_WASM" \
  --source-account "$SOROBAN_SOURCE" \
  --rpc-url "$SOROBAN_RPC_URL" \
  --network-passphrase "$SOROBAN_NETWORK_PASSPHRASE" \
  >"$ROOT_DIR/.soroban/bettapay_settlement_id.txt"

SETTLEMENT_ID="$(tr -d '\n' <"$ROOT_DIR/.soroban/bettapay_settlement_id.txt")"
assert_contract_id "$SETTLEMENT_ID" "Settlement Contract ID"
log_success "Settlement contract deployed: $SETTLEMENT_ID"

# Deploy governance contract
log_info "Deploying Governance contract..."
soroban contract deploy \
  --wasm "$GOVERNANCE_WASM" \
  --source-account "$SOROBAN_SOURCE" \
  --rpc-url "$SOROBAN_RPC_URL" \
  --network-passphrase "$SOROBAN_NETWORK_PASSPHRASE" \
  >"$ROOT_DIR/.soroban/bettapay_governance_id.txt"

GOVERNANCE_ID="$(tr -d '\n' <"$ROOT_DIR/.soroban/bettapay_governance_id.txt")"
assert_contract_id "$GOVERNANCE_ID" "Governance Contract ID"
log_success "Governance contract deployed: $GOVERNANCE_ID"

# Deployment order and one-shot init recovery notes: see ../DEPLOYMENT.md.
# Initialize settlement before governance; settlement stores the governance
# address without calling it, but a successful init must not be repeated.
# Initialize settlement contract
log_info "Initializing Settlement contract with admin set..."
ADMINS="[\"${SOROBAN_SOURCE_ADDRESS}\"]"
invoke_contract_init "$SETTLEMENT_ID" "$SOROBAN_SOURCE" "$SOROBAN_SOURCE_ADDRESS" "$ADMINS" 1 \
  --governance "$GOVERNANCE_ID" --recovery-address "$RECOVERY_ADDRESS"
log_success "Settlement contract initialized."

# Initialize governance contract
log_info "Initializing Governance contract with admin set..."
invoke_contract_init "$GOVERNANCE_ID" "$SOROBAN_SOURCE" "$SOROBAN_SOURCE_ADDRESS" "$ADMINS" 1 \
  --recovery-address "$RECOVERY_ADDRESS"
log_success "Governance contract initialized."

# Print summary
echo -e "\n========================================================================"
echo -e "  ${GREEN}${BOLD}Simulation Bootstrap Complete${NC}"
echo -e "========================================================================"
echo -e "  Source Identity:      ${BOLD}$SOROBAN_SOURCE${NC}"
echo -e "  Source address:       ${BOLD}$SOROBAN_SOURCE_ADDRESS${NC}"
echo -e "  Recovery address:     ${BOLD}$RECOVERY_ADDRESS${NC}"
echo -e "  Settlement contract:  ${GREEN}${BOLD}$SETTLEMENT_ID${NC}"
echo -e "  Governance contract:  ${GREEN}${BOLD}$GOVERNANCE_ID${NC}"
echo -e "========================================================================\n"
