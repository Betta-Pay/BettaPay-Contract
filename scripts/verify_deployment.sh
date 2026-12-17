#!/usr/bin/env bash
# BettaPay — Deployment Verifier
#
# Read-only check, run after deploy and initialization, that both contracts are
# set up and wired together as expected.
#
# Usage:
#   bash scripts/verify_deployment.sh -s C... -g C... [options]
#
# Options:
#   -s, --settlement-id C...    Settlement contract (or SETTLEMENT_CONTRACT_ID).
#   -g, --governance-id C...    Governance contract (or GOVERNANCE_CONTRACT_ID).
#   -a, --admins G...,G...      Admins that must be present (or EXPECTED_ADMINS).
#   -t, --threshold N           Expected threshold (or EXPECTED_THRESHOLD).
#   -R, --recovery G...         Expected recovery address
#                               (or EXPECTED_RECOVERY_ADDRESS).
#   -v, --schema-version N      Expected schema version
#                               (or EXPECTED_SCHEMA_VERSION, default 1).
#   -r, --rpc-url URL           Soroban RPC endpoint (or SOROBAN_RPC_URL).
#   -p, --network-passphrase P  Network (or SOROBAN_NETWORK_PASSPHRASE).
#   -h, --help                  Show this help.
#
# SOROBAN_SOURCE names the identity used to simulate calls (default
# bettapay-admin). Nothing is signed or changed on chain.
#
# Exit codes: 0 = all checks pass, 1 = a check failed, 2 = usage error.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib/common.sh
source "${SCRIPT_DIR}/lib/common.sh"

SETTLEMENT_ID="${SETTLEMENT_CONTRACT_ID:-}"
GOVERNANCE_ID="${GOVERNANCE_CONTRACT_ID:-}"
EXPECTED_ADMINS="${EXPECTED_ADMINS:-}"
EXPECTED_THRESHOLD="${EXPECTED_THRESHOLD:-}"
EXPECTED_RECOVERY_ADDRESS="${EXPECTED_RECOVERY_ADDRESS:-}"
EXPECTED_SCHEMA_VERSION="${EXPECTED_SCHEMA_VERSION:-1}"
SOROBAN_RPC_URL="${SOROBAN_RPC_URL:-https://soroban-testnet.stellar.org}"
SOROBAN_NETWORK_PASSPHRASE="${SOROBAN_NETWORK_PASSPHRASE:-Test SDF Network ; September 2015}"
SOROBAN_SOURCE="${SOROBAN_SOURCE:-bettapay-admin}"

usage() {
  sed -n '3,28p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    -s|--settlement-id)
      require_arg "$1" "$#" 2; SETTLEMENT_ID="$2"; shift 2 ;;
    -g|--governance-id)
      require_arg "$1" "$#" 2; GOVERNANCE_ID="$2"; shift 2 ;;
    -a|--admins)
      require_arg "$1" "$#" 2; EXPECTED_ADMINS="$2"; shift 2 ;;
    -t|--threshold)
      require_arg "$1" "$#" 2; EXPECTED_THRESHOLD="$2"; shift 2 ;;
    -R|--recovery)
      require_arg "$1" "$#" 2; EXPECTED_RECOVERY_ADDRESS="$2"; shift 2 ;;
    -v|--schema-version)
      require_arg "$1" "$#" 2; EXPECTED_SCHEMA_VERSION="$2"; shift 2 ;;
    -r|--rpc-url)
      require_arg "$1" "$#" 2; SOROBAN_RPC_URL="$2"; shift 2 ;;
    -p|--network-passphrase)
      require_arg "$1" "$#" 2; SOROBAN_NETWORK_PASSPHRASE="$2"; shift 2 ;;
    -h|--help)
      usage; exit 0 ;;
    *)
      log_error "Unknown option: $1"; usage >&2; exit 2 ;;
  esac
done

if [ -z "$SETTLEMENT_ID" ] || [ -z "$GOVERNANCE_ID" ]; then
  log_error "Both --settlement-id and --governance-id are required."
  usage >&2
  exit 2
fi
assert_command soroban
assert_contract_id "$SETTLEMENT_ID" "settlement contract ID"
assert_contract_id "$GOVERNANCE_ID" "governance contract ID"

FAILURES=0
fail() {
  log_error "$1"
  FAILURES=$((FAILURES + 1))
}

# Read one value into REPLY_VALUE, recording a failure if the call does not work.
REPLY_VALUE=""
read_value() {
  if ! REPLY_VALUE="$(invoke_view "$2" "$3")" || [ -z "$REPLY_VALUE" ]; then
    fail "$1: $3 could not be read"
    return 1
  fi
}

check_contract() {
  local name="$1" id="$2"
  local admins count expected

  if read_value "$name" "$id" get_admin; then
    admins="${REPLY_VALUE#[}"
    admins="${admins%]}"
    if [ -z "$admins" ]; then
      fail "$name: admin set is empty"
    else
      log_success "$name: admins are $admins"
      for expected in ${EXPECTED_ADMINS//,/ }; do
        [[ ",$admins," == *",$expected,"* ]] || fail "$name: expected admin $expected is missing"
      done
      count="$(printf '%s' "$admins" | tr ',' '\n' | grep -c .)"
      if read_value "$name" "$id" get_threshold; then
        if ! [[ "$REPLY_VALUE" =~ ^[0-9]+$ ]] || [ "$REPLY_VALUE" -lt 1 ] || [ "$REPLY_VALUE" -gt "$count" ]; then
          fail "$name: threshold $REPLY_VALUE is not between 1 and $count"
        elif [ -n "$EXPECTED_THRESHOLD" ] && [ "$REPLY_VALUE" != "$EXPECTED_THRESHOLD" ]; then
          fail "$name: threshold is $REPLY_VALUE, expected $EXPECTED_THRESHOLD"
        else
          log_success "$name: threshold is $REPLY_VALUE of $count"
        fi
      fi
    fi
  fi

  if read_value "$name" "$id" get_recovery_address; then
    if [ -n "$EXPECTED_RECOVERY_ADDRESS" ] && [ "$REPLY_VALUE" != "$EXPECTED_RECOVERY_ADDRESS" ]; then
      fail "$name: recovery address is $REPLY_VALUE, expected $EXPECTED_RECOVERY_ADDRESS"
    else
      log_success "$name: recovery address is $REPLY_VALUE"
    fi
  fi

  if read_value "$name" "$id" version; then
    if [ "$REPLY_VALUE" != "$EXPECTED_SCHEMA_VERSION" ]; then
      fail "$name: schema version is $REPLY_VALUE, expected $EXPECTED_SCHEMA_VERSION"
    else
      log_success "$name: schema version is $REPLY_VALUE"
    fi
  fi
}

check_contract settlement "$SETTLEMENT_ID"
check_contract governance "$GOVERNANCE_ID"

# Only the settlement contract has a governance link and capability flags.
if read_value settlement "$SETTLEMENT_ID" get_governance; then
  if [ "$REPLY_VALUE" != "$GOVERNANCE_ID" ]; then
    fail "settlement: governance is $REPLY_VALUE, expected $GOVERNANCE_ID"
  else
    log_success "settlement: governance link is correct"
  fi
fi
if read_value settlement "$SETTLEMENT_ID" get_capabilities; then
  if [ "$REPLY_VALUE" = "{}" ]; then
    fail "settlement: no capabilities are advertised"
  else
    log_success "settlement: capabilities are $REPLY_VALUE"
  fi
fi

if [ "$FAILURES" -gt 0 ]; then
  log_error "Deployment verification failed: $FAILURES check(s)."
  exit 1
fi
log_success "Deployment verification passed."
