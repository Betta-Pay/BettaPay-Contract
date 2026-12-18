#!/usr/bin/env bash
# BettaPay — Shared helper library for shell scripts
# Source this file from other scripts in the `scripts/` directory.

# ---- ANSI color codes ---------------------------------------------------
BOLD='\033[1m'
BLUE='\033[34m'
GREEN='\033[32m'
YELLOW='\033[33m'
RED='\033[31m'
NC='\033[0m' # No Color

# ---- Logging helpers ----------------------------------------------------
log_info() {
  echo -e "${BLUE}${BOLD}[INFO]${NC} $1"
}

log_success() {
  echo -e "${GREEN}${BOLD}[SUCCESS]${NC} $1"
}

log_warn() {
  echo -e "${YELLOW}${BOLD}[WARNING]${NC} $1"
}

log_error() {
  echo -e "${RED}${BOLD}[ERROR]${NC} $1" >&2
}

# ---- Assertion helpers --------------------------------------------------
# Guard for option-parsing loops: call as `require_arg "$1" "$#" [exit_code]`
# before reading "$2" / `shift 2`. Prints a clear error and exits non-zero
# when the flag was given without a value (avoids an unbound-variable crash
# under `set -u`).
require_arg() {
  local flag="$1" argc="$2" code="${3:-1}"
  if [ "$argc" -lt 2 ]; then
    log_error "Option '$flag' requires a value."
    exit "$code"
  fi
}

# Install hint for the CLI tools the scripts depend on.
tool_install_hint() {
  case "$1" in
    stellar | soroban) echo "Install the Stellar CLI: https://developers.stellar.org/docs/tools/cli/install-cli" ;;
    jq) echo "Install jq: https://jqlang.github.io/jq/download/" ;;
    *) echo "Install '$1' and make sure it is on your PATH." ;;
  esac
}

assert_command() {
  local cmd="$1"
  if ! command -v "$cmd" >/dev/null 2>&1; then
    log_error "Required command '$cmd' is not installed or not in PATH. $(tool_install_hint "$cmd")"
    exit 1
  fi
}

# Check several tools at once and report every missing one before exiting.
# Usage: require_tools stellar jq
require_tools() {
  local tool missing=0
  for tool in "$@"; do
    if ! command -v "$tool" >/dev/null 2>&1; then
      log_error "Missing required tool '$tool'. $(tool_install_hint "$tool")"
      missing=1
    fi
  done
  if [ "$missing" -ne 0 ]; then
    exit 1
  fi
}

# Fail fast when an environment variable is unset or empty.
# Usage: require_env NAME [HINT]
require_env() {
  local name="$1" hint="${2:-}"
  if [ -z "${!name:-}" ]; then
    log_error "Required environment variable '$name' is not set.${hint:+ $hint}"
    exit 1
  fi
}

# Print the installed Stellar CLI version (e.g. 21.5.0), or nothing when it cannot be detected.
stellar_cli_version() {
  local bin out
  for bin in stellar soroban; do
    if command -v "$bin" >/dev/null 2>&1; then
      out="$("$bin" --version 2>/dev/null | head -n 1)" || true
      if [[ "$out" =~ ([0-9]+([.][0-9]+)+) ]]; then
        printf '%s\n' "${BASH_REMATCH[1]}"
      fi
      return 0
    fi
  done
  return 0
}

assert_file_exists() {
  local file="$1"
  if [ ! -f "$file" ]; then
    log_error "Required file '$file' not found."
    exit 1
  fi
}

assert_non_empty() {
  local val="$1"
  local name="$2"
  if [ -z "$val" ]; then
    log_error "Assertion failed: '$name' is empty."
    exit 1
  fi
}

assert_stellar_address() {
  local addr="$1"
  local name="$2"
  assert_non_empty "$addr" "$name"
  if [[ ! "$addr" =~ ^G[A-Z2-7]{55}$ ]]; then
    log_error "Assertion failed: '$name' ('$addr') is not a valid Stellar address."
    exit 1
  fi
}

assert_contract_id() {
  local id="$1"
  local name="$2"
  assert_non_empty "$id" "$name"
  if [[ ! "$id" =~ ^C[A-Z2-7]{55}$ ]]; then
    log_error "Assertion failed: '$name' ('$id') is not a valid Soroban contract address."
    exit 1
  fi
}

# Print the value of `pub const NAME: u32 = N;` from a Rust source file.
read_rust_u32() {
  local file="$1" name="$2"
  assert_file_exists "$file"
  sed -n "s/^pub const ${name}: u32 = \([0-9_]*\);.*/\1/p" "$file" | tr -d '_'
}

# Print the value of `pub const NAME: u64 = <a * b * c>;` from a Rust source
# file. Only plain integer products are evaluated, so nothing from the file is
# ever executed by the shell.
read_rust_u64_expr() {
  local file="$1" name="$2" expr
  assert_file_exists "$file"
  expr="$(sed -n "s/^pub const ${name}: u64 = \([0-9_ *]*\);.*/\1/p" "$file" | tr -d '_')"
  if [[ ! "$expr" =~ ^[0-9]+([[:space:]]*\*[[:space:]]*[0-9]+)*$ ]]; then
    log_error "Could not read numeric constant '$name' from $file."
    exit 1
  fi
  echo $((expr))
}

# Format a number of seconds as e.g. "6d 23h 59m 10s".
format_duration() {
  local total="$1"
  printf '%sd %sh %sm %ss' $((total / 86400)) $((total % 86400 / 3600)) $((total % 3600 / 60)) $((total % 60))
}

assert_reason_code() {
  local reason="$1" max="$2"
  if [[ ! "$reason" =~ ^[0-9]{1,9}$ ]] || ((10#$reason > max)); then
    log_error "Assertion failed: reason code '$reason' must be an integer from 0 to $max."
    exit 1
  fi
}

# Call a read-only entry point and print the reply without quotes or spaces.
# Uses SOROBAN_SOURCE, SOROBAN_RPC_URL and SOROBAN_NETWORK_PASSPHRASE.
# Usage: invoke_view CONTRACT_ID FUNCTION
invoke_view() {
  local reply
  require_env SOROBAN_SOURCE "Set it to the source account or identity name."
  require_env SOROBAN_RPC_URL "Set it to the RPC endpoint of the target network."
  require_env SOROBAN_NETWORK_PASSPHRASE "Set it to the network passphrase of the target network."
  reply="$(soroban contract invoke \
    --id "$1" \
    --source-account "$SOROBAN_SOURCE" \
    --rpc-url "$SOROBAN_RPC_URL" \
    --network-passphrase "$SOROBAN_NETWORK_PASSPHRASE" \
    -- \
    "$2")" || return 1
  printf '%s' "$reply" | tr -d '"[:space:]'
}

# Invoke a contract's multisig-aware init entry point. Keeping the shared flags
# here prevents deployment scripts from drifting from the contract interface.
# Usage: invoke_contract_init CONTRACT_ID SOURCE DEPLOYER ADMINS THRESHOLD [EXTRA_INIT_ARGS...]
invoke_contract_init() {
  local contract_id="$1"
  local source_account="$2"
  local deployer="$3"
  local admins="$4"
  local threshold="$5"
  shift 5
  require_env SOROBAN_RPC_URL "Set it to the RPC endpoint of the target network."
  require_env SOROBAN_NETWORK_PASSPHRASE "Set it to the network passphrase of the target network."

  soroban contract invoke \
    --id "$contract_id" \
    --source-account "$source_account" \
    --rpc-url "$SOROBAN_RPC_URL" \
    --network-passphrase "$SOROBAN_NETWORK_PASSPHRASE" \
    -- \
    init --deployer "$deployer" --admins "$admins" --threshold "$threshold" "$@"
}
