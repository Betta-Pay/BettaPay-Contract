#!/usr/bin/env bash
# BettaPay — Contract ABI export
# Dumps each contract's spec from its release WASM as JSON for backend and
# frontend clients.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source "${SCRIPT_DIR}/lib/common.sh"
ROOT_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"

: "${SOROBAN:=soroban}"
WASM_DIR="$ROOT_DIR/target/wasm32-unknown-unknown/release"
OUT_DIR="$ROOT_DIR/artifacts/abi"
CONTRACTS=(governance_contract settlement_contract)

usage() {
  local code="${1:-0}"
  local out=1
  [ "$code" -eq 0 ] || out=2
  cat >&"$out" <<EOF
Usage: $(basename "$0") [OPTIONS]

Export contract ABIs as JSON. Build first with: make build

Options:
  -w, --wasm-dir DIR   Directory holding the release WASMs
                       (default: target/wasm32-unknown-unknown/release)
  -o, --out-dir DIR    Output directory (default: artifacts/abi)
  -h, --help           Show this help message and exit

The CLI binary can be overridden with the SOROBAN environment variable.
EOF
  exit "$code"
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    -w|--wasm-dir)
      require_arg "$1" "$#"; WASM_DIR="$2"; shift 2 ;;
    -o|--out-dir)
      require_arg "$1" "$#"; OUT_DIR="$2"; shift 2 ;;
    -h|--help)
      usage ;;
    *)
      log_error "Unknown option: $1"
      usage 2 ;;
  esac
done

assert_command "$SOROBAN"
assert_command jq
for contract in "${CONTRACTS[@]}"; do
  assert_file_exists "$WASM_DIR/$contract.wasm"
done

# Newer CLIs replaced `bindings json` with `info interface`.
if "$SOROBAN" contract info interface --help >/dev/null 2>&1; then
  SPEC_CMD=(contract info interface --output json)
else
  SPEC_CMD=(contract bindings json)
fi

TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT

# Write everything to a temp dir first so a failure leaves no partial export.
for contract in "${CONTRACTS[@]}"; do
  "$SOROBAN" "${SPEC_CMD[@]}" --wasm "$WASM_DIR/$contract.wasm" | jq -S . >"$TMP_DIR/$contract.json"
  if [ ! -s "$TMP_DIR/$contract.json" ]; then
    log_error "No contract spec found in $contract.wasm."
    exit 1
  fi
done

mkdir -p "$OUT_DIR"
for contract in "${CONTRACTS[@]}"; do
  mv "$TMP_DIR/$contract.json" "$OUT_DIR/$contract.json"
  log_success "Wrote $OUT_DIR/$contract.json"
done
