#!/usr/bin/env bash
# BettaPay — Stellar Testnet Deployment Script
# Run from inside BettaPay-Contract/
set -euo pipefail

# Load shared helpers
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib/common.sh
source "${SCRIPT_DIR}/lib/common.sh"

DRY_RUN=0

usage() {
  cat <<'USAGE'
Usage: bash scripts/deploy_testnet.sh [--dry-run] [--help]

Builds the Governance and Settlement contracts, deploys both to Stellar
testnet, initializes them, and prints GOVERNANCE_CONTRACT_ID and
SETTLEMENT_CONTRACT_ID as .env lines.

Options:
  --dry-run   Run the pre-flight checks and print the plan. Generates no keys,
              requests no funding, and submits no transactions.
  -h, --help  Show this help.

Environment variables:
  SOROBAN_RPC_URL              RPC endpoint (default: testnet).
  SOROBAN_NETWORK_PASSPHRASE   Network passphrase (default: testnet).
  BETTAPAY_IDENTITY            Soroban identity to deploy with (default: bettapay-admin).
  RECOVERY_ADDRESS             Recovery address (default: the admin address).
  HORIZON_URL                  Horizon endpoint for the balance check.
  MIN_BALANCE_XLM              Minimum whole-XLM balance required (default: 10).
USAGE
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --dry-run) DRY_RUN=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) log_error "Unknown option: $1"; usage >&2; exit 2 ;;
  esac
done

# Ensure Soroban CLI is available
assert_command soroban

ROOT_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"
cd "$ROOT_DIR"

: "${SOROBAN_RPC_URL:=https://soroban-testnet.stellar.org}"
: "${SOROBAN_NETWORK_PASSPHRASE:=Test SDF Network ; September 2015}"
: "${BETTAPAY_IDENTITY:=bettapay-admin}"
: "${HORIZON_URL:=https://horizon-testnet.stellar.org}"
: "${MIN_BALANCE_XLM:=10}"

log_info "Initializing deployment with RPC URL: $SOROBAN_RPC_URL"
log_info "Target identity: $BETTAPAY_IDENTITY"

# Check and generate keys
if ! soroban keys address "$BETTAPAY_IDENTITY" >/dev/null 2>&1; then
  if [ "$DRY_RUN" -eq 1 ]; then
    log_info "[dry-run] Identity '$BETTAPAY_IDENTITY' not found; a real run would generate and fund it."
    log_info "[dry-run] Pre-flight checks stop here: no keys, funding or transactions."
    exit 0
  fi
  log_info "Identity '$BETTAPAY_IDENTITY' not found. Generating new keys and funding..."
  soroban keys generate "$BETTAPAY_IDENTITY" --fund >/dev/null
  log_success "Identity keys generated successfully."
else
  log_info "Using existing identity '$BETTAPAY_IDENTITY'."
fi

ADMIN_ADDRESS="$(soroban keys address "$BETTAPAY_IDENTITY")"
assert_stellar_address "$ADMIN_ADDRESS" "Admin Address"
log_info "Admin address: $ADMIN_ADDRESS"

: "${RECOVERY_ADDRESS:=$ADMIN_ADDRESS}"
assert_stellar_address "$RECOVERY_ADDRESS" "Recovery Address"
log_info "Recovery address: $RECOVERY_ADDRESS"

if [ "$RECOVERY_ADDRESS" = "$ADMIN_ADDRESS" ]; then
  log_warn "RECOVERY_ADDRESS equals ADMIN_ADDRESS. Do not use this configuration in production:"
  log_warn "the 7-day recovery escape hatch is only useful when the recovery key is held separately."
  log_warn "Set RECOVERY_ADDRESS to a separate cold or multisig address before a production deploy."
fi

# Pre-flight: the account must exist and hold enough XLM for fees.
check_balance() {
  local body balance
  if ! body="$(curl --silent --fail "${HORIZON_URL}/accounts/${ADMIN_ADDRESS}" 2>/dev/null)"; then
    log_warn "Account ${ADMIN_ADDRESS} not found on Horizon yet; Friendbot funding will be requested."
    return 0
  fi
  # Horizon lists the native balance last.
  balance="$(printf '%s' "$body" | grep -oE '"balance":"[0-9]+' | tail -n1 | grep -oE '[0-9]+$' || true)"
  log_info "Account balance: ${balance:-unknown} XLM (minimum ${MIN_BALANCE_XLM})."
  if [ -n "$balance" ] && [ "$balance" -lt "$MIN_BALANCE_XLM" ]; then
    log_error "Balance ${balance} XLM is below the required ${MIN_BALANCE_XLM} XLM."
    return 1
  fi
}

if [ "$DRY_RUN" -eq 1 ]; then
  check_balance || log_warn "[dry-run] Balance check failed; a real run would stop here."
  log_info "[dry-run] Plan: fund via Friendbot, make optimize, deploy Settlement and Governance,"
  log_info "[dry-run]       initialize both, print GOVERNANCE_CONTRACT_ID and SETTLEMENT_CONTRACT_ID."
  log_info "[dry-run] No transactions were submitted."
  exit 0
fi

# Fund account via Friendbot
log_info "Checking friendbot funding status..."
curl --silent --fail --show-error "https://friendbot.stellar.org/?addr=${ADMIN_ADDRESS}" >/dev/null || log_warn "Friendbot funding request skipped or failed (account may already be funded)."
check_balance

# Build contracts
log_info "Building and optimizing settlement and governance contracts..."
make optimize
log_success "Optimized build completed successfully."

SETTLEMENT_WASM="${ROOT_DIR}/target/optimized/settlement_contract_opt.wasm"
GOVERNANCE_WASM="${ROOT_DIR}/target/optimized/governance_contract_opt.wasm"

assert_file_exists "$SETTLEMENT_WASM"
assert_file_exists "$GOVERNANCE_WASM"

# Deploy settlement contract
log_info "Deploying Settlement contract..."
SETTLEMENT_ID="$(
  soroban contract deploy \
    --wasm "$SETTLEMENT_WASM" \
    --source-account "$BETTAPAY_IDENTITY" \
    --rpc-url "$SOROBAN_RPC_URL" \
    --network-passphrase "$SOROBAN_NETWORK_PASSPHRASE"
)"
assert_contract_id "$SETTLEMENT_ID" "Settlement Contract ID"
log_success "Settlement contract deployed: $SETTLEMENT_ID"

# Deploy governance contract
log_info "Deploying Governance contract..."
GOVERNANCE_ID="$(
  soroban contract deploy \
    --wasm "$GOVERNANCE_WASM" \
    --source-account "$BETTAPAY_IDENTITY" \
    --rpc-url "$SOROBAN_RPC_URL" \
    --network-passphrase "$SOROBAN_NETWORK_PASSPHRASE"
)"
assert_contract_id "$GOVERNANCE_ID" "Governance Contract ID"
log_success "Governance contract deployed: $GOVERNANCE_ID"

# Deployment order and one-shot init recovery notes: see ../DEPLOYMENT.md.
# Initialize settlement before governance; settlement stores the governance
# address without calling it, but a successful init must not be repeated.
# Initialize settlement contract
log_info "Initializing Settlement contract with admin set..."
ADMINS="[\"${ADMIN_ADDRESS}\"]"
invoke_contract_init "$SETTLEMENT_ID" "$BETTAPAY_IDENTITY" "$ADMIN_ADDRESS" "$ADMINS" 1 \
  --governance "$GOVERNANCE_ID" --recovery-address "$RECOVERY_ADDRESS"
log_success "Settlement contract initialized."

# Initialize governance contract
log_info "Initializing Governance contract with admin set..."
invoke_contract_init "$GOVERNANCE_ID" "$BETTAPAY_IDENTITY" "$ADMIN_ADDRESS" "$ADMINS" 1 \
  --recovery-address "$RECOVERY_ADDRESS"
log_success "Governance contract initialized."

# Print summary
echo -e "\n========================================================================"
echo -e "  ${GREEN}${BOLD}BettaPay Testnet Deployment Complete${NC}"
echo -e "========================================================================"
echo -e "  Identity:             ${BOLD}$BETTAPAY_IDENTITY${NC}"
echo -e "  Admin address:        ${BOLD}$ADMIN_ADDRESS${NC}"
echo -e "  Recovery address:     ${BOLD}$RECOVERY_ADDRESS${NC}"
echo -e "  Settlement contract:  ${GREEN}${BOLD}$SETTLEMENT_ID${NC}"
echo -e "  Governance contract:  ${GREEN}${BOLD}$GOVERNANCE_ID${NC}"
echo -e "========================================================================"
echo -e "\n.env values:"
echo "GOVERNANCE_CONTRACT_ID=${GOVERNANCE_ID}"
echo "SETTLEMENT_CONTRACT_ID=${SETTLEMENT_ID}"
echo -e "\n${YELLOW}${BOLD}Next Steps:${NC}"
echo -e "  After deployment, update the contract IDs in:"
echo -e "  - BettaPay-Frontend (https://github.com/org/BettaPay-Frontend) .env"
echo -e "  - BettaPay-Backend (https://github.com/org/BettaPay-Backend) .env"
echo -e "========================================================================\n"
