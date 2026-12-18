#!/usr/bin/env bash
# BettaPay — Stellar Mainnet Deployment Script
# Run from inside BettaPay-Contract/
#
# Usage:
#   bash scripts/deploy_mainnet.sh --identity NAME --rpc-url URL \
#     --network-passphrase "Public Global Stellar Network ; September 2015" \
#     --admins G...,G...,G... --threshold 2 --recovery-address G... \
#     [--dry-run] [--confirm-mainnet]
#
# Options:
#   --identity NAME              Soroban identity that signs and pays (required).
#   --rpc-url URL                Mainnet Soroban RPC endpoint (required; no default).
#   --network-passphrase TEXT    Must be the mainnet passphrase (required; no default).
#   --admins G...,G...           Comma-separated admin addresses (at least 2).
#   --threshold N                Signatures required, 2 <= N <= number of admins.
#   --recovery-address G...      Recovery address; must not be an admin (required).
#   --confirm-mainnet            Skip the interactive prompt (for CI).
#   --dry-run                    Run every check and print the WASM hashes, but
#                                build nothing and submit no transactions.
#   -h, --help                   Show this help.
#
# Safety: the script refuses the testnet passphrase, a single admin, a
# threshold of 1, and a recovery address that is also an admin.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib/common.sh
source "${SCRIPT_DIR}/lib/common.sh"

ROOT_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"
cd "$ROOT_DIR"

MAINNET_PASSPHRASE="Public Global Stellar Network ; September 2015"
TESTNET_PASSPHRASE="Test SDF Network ; September 2015"

IDENTITY=""
RPC_URL=""
PASSPHRASE=""
ADMINS_CSV=""
THRESHOLD=""
RECOVERY_ADDRESS=""
CONFIRM=0
DRY_RUN=0

usage() {
  local code="${1:-0}"
  if [ "$code" -eq 0 ]; then
    sed -n '3,/^$/p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
  else
    sed -n '3,/^$/p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//' >&2
  fi
  exit "$code"
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --identity) require_arg "$1" "$#" 2; IDENTITY="$2"; shift 2 ;;
    --rpc-url) require_arg "$1" "$#" 2; RPC_URL="$2"; shift 2 ;;
    --network-passphrase) require_arg "$1" "$#" 2; PASSPHRASE="$2"; shift 2 ;;
    --admins) require_arg "$1" "$#" 2; ADMINS_CSV="$2"; shift 2 ;;
    --threshold) require_arg "$1" "$#" 2; THRESHOLD="$2"; shift 2 ;;
    --recovery-address) require_arg "$1" "$#" 2; RECOVERY_ADDRESS="$2"; shift 2 ;;
    --confirm-mainnet) CONFIRM=1; shift ;;
    --dry-run) DRY_RUN=1; shift ;;
    -h|--help) usage ;;
    *) log_error "Unknown option: $1"; usage 2 ;;
  esac
done

# ---- Validate: nothing here can default to testnet or a dev key -------------

for var in IDENTITY RPC_URL PASSPHRASE ADMINS_CSV THRESHOLD RECOVERY_ADDRESS; do
  if [ -z "${!var}" ]; then
    log_error "Missing required option for ${var}. Mainnet has no defaults."
    usage 2
  fi
done

if [ "$PASSPHRASE" = "$TESTNET_PASSPHRASE" ]; then
  log_error "Refusing to run: the testnet passphrase was given. Use scripts/deploy_testnet.sh."
  exit 1
fi
if [ "$PASSPHRASE" != "$MAINNET_PASSPHRASE" ]; then
  log_error "Refusing to run: --network-passphrase must be exactly '${MAINNET_PASSPHRASE}'."
  exit 1
fi
case "$RPC_URL" in
  *testnet*|*localhost*|*127.0.0.1*)
    log_error "Refusing to run: --rpc-url '${RPC_URL}' does not look like a mainnet endpoint."
    exit 1 ;;
esac

IFS=',' read -r -a ADMIN_LIST <<<"$ADMINS_CSV"
ADMIN_COUNT="${#ADMIN_LIST[@]}"
if [ "$ADMIN_COUNT" -lt 2 ]; then
  log_error "Refusing to run: mainnet needs at least 2 admins (single-key setups are for dev only)."
  exit 1
fi
for admin in "${ADMIN_LIST[@]}"; do
  assert_stellar_address "$admin" "Admin address"
done
if [[ ! "$THRESHOLD" =~ ^[0-9]+$ ]] || [ "$THRESHOLD" -lt 2 ] || [ "$THRESHOLD" -gt "$ADMIN_COUNT" ]; then
  log_error "Refusing to run: --threshold must be an integer from 2 to ${ADMIN_COUNT}."
  exit 1
fi
assert_stellar_address "$RECOVERY_ADDRESS" "Recovery address"
for admin in "${ADMIN_LIST[@]}"; do
  if [ "$admin" = "$RECOVERY_ADDRESS" ]; then
    log_error "Refusing to run: the recovery address must not be one of the admins."
    exit 1
  fi
done

# ---- Admin set as the JSON array the init entry point expects ---------------

ADMINS_JSON="["
for i in "${!ADMIN_LIST[@]}"; do
  [ "$i" -eq 0 ] || ADMINS_JSON+=","
  ADMINS_JSON+="\"${ADMIN_LIST[$i]}\""
done
ADMINS_JSON+="]"

SETTLEMENT_WASM="${ROOT_DIR}/target/optimized/settlement_contract_opt.wasm"
GOVERNANCE_WASM="${ROOT_DIR}/target/optimized/governance_contract_opt.wasm"

sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print $1}'
  else
    shasum -a 256 "$1" | awk '{print $1}'
  fi
}

log_info "Network:    mainnet (${RPC_URL})"
log_info "Identity:   ${IDENTITY}"
log_info "Admins:     ${ADMIN_COUNT} (threshold ${THRESHOLD})"
log_info "Recovery:   ${RECOVERY_ADDRESS}"

if [ "$DRY_RUN" -eq 1 ]; then
  log_info "[dry-run] All checks passed. Would run 'make optimize', print the WASM hashes,"
  log_info "[dry-run] deploy Settlement and Governance, and initialize both."
  for wasm in "$SETTLEMENT_WASM" "$GOVERNANCE_WASM"; do
    if [ -f "$wasm" ]; then
      log_info "[dry-run] $(basename "$wasm") sha256: $(sha256_of "$wasm")"
    else
      log_info "[dry-run] $(basename "$wasm") not built yet."
    fi
  done
  log_info "[dry-run] No transactions were submitted."
  exit 0
fi

assert_command soroban

# ---- Build, show hashes, confirm --------------------------------------------

log_info "Building and optimizing contracts..."
make optimize
assert_file_exists "$SETTLEMENT_WASM"
assert_file_exists "$GOVERNANCE_WASM"

log_warn "Settlement WASM sha256: $(sha256_of "$SETTLEMENT_WASM")"
log_warn "Governance WASM sha256: $(sha256_of "$GOVERNANCE_WASM")"

if [ "$CONFIRM" -ne 1 ]; then
  if [ ! -t 0 ]; then
    log_error "Not a terminal: pass --confirm-mainnet to deploy non-interactively."
    exit 1
  fi
  read -r -p "Type 'deploy mainnet' to deploy these contracts to MAINNET: " answer
  if [ "$answer" != "deploy mainnet" ]; then
    log_error "Not confirmed. Nothing was deployed."
    exit 1
  fi
fi

DEPLOYER="$(soroban keys address "$IDENTITY")"
assert_stellar_address "$DEPLOYER" "Deployer address"

export SOROBAN_RPC_URL="$RPC_URL"
export SOROBAN_NETWORK_PASSPHRASE="$PASSPHRASE"

deploy_wasm() {
  soroban contract deploy \
    --wasm "$1" \
    --source-account "$IDENTITY" \
    --rpc-url "$RPC_URL" \
    --network-passphrase "$PASSPHRASE"
}

log_info "Deploying Settlement contract..."
SETTLEMENT_ID="$(deploy_wasm "$SETTLEMENT_WASM")"
assert_contract_id "$SETTLEMENT_ID" "Settlement Contract ID"

log_info "Deploying Governance contract..."
GOVERNANCE_ID="$(deploy_wasm "$GOVERNANCE_WASM")"
assert_contract_id "$GOVERNANCE_ID" "Governance Contract ID"

log_info "Initializing Settlement contract..."
invoke_contract_init "$SETTLEMENT_ID" "$IDENTITY" "$DEPLOYER" "$ADMINS_JSON" "$THRESHOLD" \
  --governance "$GOVERNANCE_ID" --recovery-address "$RECOVERY_ADDRESS"

log_info "Initializing Governance contract..."
invoke_contract_init "$GOVERNANCE_ID" "$IDENTITY" "$DEPLOYER" "$ADMINS_JSON" "$THRESHOLD" \
  --recovery-address "$RECOVERY_ADDRESS"

log_success "Mainnet deployment complete."
echo "GOVERNANCE_CONTRACT_ID=${GOVERNANCE_ID}"
echo "SETTLEMENT_CONTRACT_ID=${SETTLEMENT_ID}"
