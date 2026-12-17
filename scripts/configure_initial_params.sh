#!/usr/bin/env bash
# BettaPay — seed initial protocol parameters on a freshly deployed pair of contracts.
#
# Sets, through the admin entry points:
#   1. Governance  set_fee_config      (platform / network fee in bps)
#   2. Settlement  set_default_rule    (default settlement rule)
#   3. Governance  upsert_anchor       (one call per --anchor ASSET=ANCHOR)
#
# The script is idempotent: every value is read back first and the write is
# skipped when the contract already holds the requested value, so it is safe to
# re-run after a partial failure.
#
# Usage:
#   scripts/configure_initial_params.sh --settlement C... --governance C... [options]
#
# Options:
#   --network NAME            testnet (default) or mainnet. Mainnet needs
#                             SOROBAN_RPC_URL set and --yes for real writes.
#   --settlement ID           Settlement contract id (or $SETTLEMENT_ID)
#   --governance ID           Governance contract id (or $GOVERNANCE_ID)
#   -a, --source-account ID   Admin identity (default: $BETTAPAY_IDENTITY, "bettapay-admin")
#   --platform-fee-bps N      Platform fee, 5-5000 (default 100)
#   --network-fee-bps N       Network fee, 5-5000 (default 50); the two fees must sum to <= 10000
#   --settlement-delay N      Settlement delay in ledgers (default 0)
#   --auto-settle BOOL        true (default) or false
#   --anchor ASSET=ANCHOR     Supported anchor for an asset contract; repeatable
#   --yes                     Confirm writes on mainnet
#   --dry-run                 Print what would change and the commands; send nothing
#   -h, --help                Show this help
#
# Environment: SOROBAN_RPC_URL, SOROBAN_NETWORK_PASSPHRASE (defaulted for testnet).
# The admin identity must be able to authorize alone (threshold 1); for a
# multisig admin set use the timelock tooling instead.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib/common.sh
source "${SCRIPT_DIR}/lib/common.sh"

usage() {
  sed -n '2,/^set -euo pipefail$/p' "${BASH_SOURCE[0]}" | sed '$d' | sed 's/^# \{0,1\}//'
}

NETWORK="testnet"
SETTLEMENT_ID="${SETTLEMENT_ID:-}"
GOVERNANCE_ID="${GOVERNANCE_ID:-}"
SOURCE="${BETTAPAY_IDENTITY:-bettapay-admin}"
PLATFORM_FEE_BPS=100
NETWORK_FEE_BPS=50
SETTLEMENT_DELAY=0
AUTO_SETTLE="true"
ANCHORS=()
ASSUME_YES=0
DRY_RUN=0

while [ "$#" -gt 0 ]; do
  case "$1" in
    -h | --help) usage; exit 0 ;;
    --dry-run) DRY_RUN=1; shift ;;
    --yes) ASSUME_YES=1; shift ;;
    --network) require_arg "$1" "$#" 2; NETWORK="$2"; shift 2 ;;
    --settlement) require_arg "$1" "$#" 2; SETTLEMENT_ID="$2"; shift 2 ;;
    --governance) require_arg "$1" "$#" 2; GOVERNANCE_ID="$2"; shift 2 ;;
    -a | --source-account) require_arg "$1" "$#" 2; SOURCE="$2"; shift 2 ;;
    --platform-fee-bps) require_arg "$1" "$#" 2; PLATFORM_FEE_BPS="$2"; shift 2 ;;
    --network-fee-bps) require_arg "$1" "$#" 2; NETWORK_FEE_BPS="$2"; shift 2 ;;
    --settlement-delay) require_arg "$1" "$#" 2; SETTLEMENT_DELAY="$2"; shift 2 ;;
    --auto-settle) require_arg "$1" "$#" 2; AUTO_SETTLE="$2"; shift 2 ;;
    --anchor) require_arg "$1" "$#" 2; ANCHORS+=("$2"); shift 2 ;;
    *)
      log_error "Unknown option '$1'. Run with --help for usage."
      exit 2
      ;;
  esac
done

# ---- validation (fails before anything is sent) ---------------------------
require_tools soroban jq

is_uint() { [[ "$1" =~ ^[0-9]{1,9}$ ]]; }

case "$NETWORK" in
  testnet)
    : "${SOROBAN_RPC_URL:=https://soroban-testnet.stellar.org}"
    : "${SOROBAN_NETWORK_PASSPHRASE:=Test SDF Network ; September 2015}"
    ;;
  mainnet)
    require_env SOROBAN_RPC_URL "Set it explicitly for mainnet; there is no default."
    : "${SOROBAN_NETWORK_PASSPHRASE:=Public Global Stellar Network ; September 2015}"
    if [ "$DRY_RUN" -eq 0 ] && [ "$ASSUME_YES" -ne 1 ]; then
      log_error "Refusing to write to mainnet without --yes. Use --dry-run to preview."
      exit 1
    fi
    ;;
  *)
    log_error "--network must be 'testnet' or 'mainnet' (got '$NETWORK')."
    exit 2
    ;;
esac
export SOROBAN_RPC_URL SOROBAN_NETWORK_PASSPHRASE

assert_contract_id "$SETTLEMENT_ID" "--settlement (or SETTLEMENT_ID)"
assert_contract_id "$GOVERNANCE_ID" "--governance (or GOVERNANCE_ID)"

for pair in "platform-fee-bps:$PLATFORM_FEE_BPS" "network-fee-bps:$NETWORK_FEE_BPS"; do
  name="${pair%%:*}"
  value="${pair#*:}"
  if ! is_uint "$value" || ((10#$value < 5 || 10#$value > 5000)); then
    log_error "--$name must be an integer from 5 to 5000 (got '$value')."
    exit 2
  fi
done
if ((10#$PLATFORM_FEE_BPS + 10#$NETWORK_FEE_BPS > 10000)); then
  log_error "Platform and network fees must sum to at most 10000 bps."
  exit 2
fi
if ! is_uint "$SETTLEMENT_DELAY"; then
  log_error "--settlement-delay must be a non-negative integer (got '$SETTLEMENT_DELAY')."
  exit 2
fi
if [ "$AUTO_SETTLE" != "true" ] && [ "$AUTO_SETTLE" != "false" ]; then
  log_error "--auto-settle must be 'true' or 'false' (got '$AUTO_SETTLE')."
  exit 2
fi
for entry in ${ANCHORS[@]+"${ANCHORS[@]}"}; do
  if [[ "$entry" != *=* ]]; then
    log_error "--anchor expects ASSET=ANCHOR (got '$entry')."
    exit 2
  fi
  assert_contract_id "${entry%%=*}" "anchor asset in '$entry'"
  if [[ ! "${entry#*=}" =~ ^[GC][A-Z2-7]{55}$ ]]; then
    log_error "Anchor address in '$entry' is not a valid Stellar address."
    exit 2
  fi
done

ADMIN_ADDRESS="$(soroban keys address "$SOURCE")" || {
  log_error "Identity '$SOURCE' not found. Create it with 'soroban keys generate $SOURCE' or pass --source-account."
  exit 1
}
assert_stellar_address "$ADMIN_ADDRESS" "Admin address of '$SOURCE'"
SIGNERS="[\"${ADMIN_ADDRESS}\"]"

# ---- helpers ---------------------------------------------------------------
invoke() {
  local id="$1"
  shift
  soroban contract invoke \
    --id "$id" \
    --source-account "$SOURCE" \
    --rpc-url "$SOROBAN_RPC_URL" \
    --network-passphrase "$SOROBAN_NETWORK_PASSPHRASE" \
    -- "$@"
}

# Current on-chain value as canonical JSON ("null" when unset or unreadable).
current_value() {
  local id="$1"
  shift
  local out
  out="$(invoke "$id" "$@" 2>/dev/null)" || out="null"
  printf '%s' "$out" | jq -cS . 2>/dev/null || printf 'null'
}

# apply LABEL WANT_JSON CURRENT_JSON CONTRACT_ID FN ARGS...
apply() {
  local label="$1" want="$2" have="$3" id="$4"
  shift 4
  want="$(printf '%s' "$want" | jq -cS .)"
  if [ "$want" = "$have" ]; then
    log_info "$label: already set, skipping."
    return 0
  fi
  if [ "$DRY_RUN" -eq 1 ]; then
    log_warn "[dry-run] $label: would change $have -> $want"
    printf '  soroban contract invoke --id %s --source-account %s -- ' "$id" "$SOURCE"
    printf '%q ' "$@"
    printf '\n'
    return 0
  fi
  invoke "$id" "$@" >/dev/null
  log_success "$label: set to $want"
}

# ---- apply -----------------------------------------------------------------
log_info "Network: $NETWORK ($SOROBAN_RPC_URL)"
log_info "Admin: $ADMIN_ADDRESS"
[ "$DRY_RUN" -eq 1 ] && log_warn "Dry run: nothing will be sent."

FEE_JSON="$(jq -cn --argjson p "$PLATFORM_FEE_BPS" --argjson n "$NETWORK_FEE_BPS" \
  '{platform_fee_bps: $p, network_fee_bps: $n}')"
apply "Governance fee_config" "$FEE_JSON" \
  "$(current_value "$GOVERNANCE_ID" get_fee_config)" "$GOVERNANCE_ID" \
  set_fee_config --signers "$SIGNERS" --config "$FEE_JSON"

RULE_JSON="$(jq -cn --argjson p "$PLATFORM_FEE_BPS" --argjson n "$NETWORK_FEE_BPS" \
  --argjson d "$SETTLEMENT_DELAY" --argjson a "$AUTO_SETTLE" \
  '{platform_fee_bps: $p, network_fee_bps: $n, settlement_delay_ledger: $d, auto_settle: $a}')"
apply "Settlement default_rule" "$RULE_JSON" \
  "$(current_value "$SETTLEMENT_ID" get_default_rule)" "$SETTLEMENT_ID" \
  set_default_rule --signers "$SIGNERS" --new_rule "$RULE_JSON"

for entry in ${ANCHORS[@]+"${ANCHORS[@]}"}; do
  asset="${entry%%=*}"
  anchor="${entry#*=}"
  apply "Governance anchor for ${asset}" "$(jq -cn --arg a "$anchor" '$a')" \
    "$(current_value "$GOVERNANCE_ID" get_anchor --asset "$asset")" "$GOVERNANCE_ID" \
    upsert_anchor --signers "$SIGNERS" --asset "$asset" --anchor "$anchor"
done

log_success "Initial parameters are in place."
