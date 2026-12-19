# Contributing to BettaPay Contracts

Thank you for contributing to the BettaPay Soroban smart contracts. This guide covers workspace setup, development workflow, and testing expectations so you can get productive quickly.

## Table of Contents

- [Prerequisites](#prerequisites)
- [Workspace Configuration](#workspace-configuration)
- [Getting Started](#getting-started)
- [Development Workflow](#development-workflow)
- [Optional: Pre-Commit Hook](#optional-pre-commit-hook)
- [Upgrades and Storage Migrations](DEVELOPMENT.md#operator-runbook-probe-upgrade-migrate-and-verify)
- [Event Topic Convention](docs/event-topics.md)
- [Testing](#testing)
- [Coverage](#coverage)
- [Dependency auditing](#dependency-auditing)
- [Deployment initialization order](DEPLOYMENT.md)
- [Fee rounding guarantees](FEE_ROUNDING.md)
- [Building WASM Binaries](#building-wasm-binaries)
- [Optional: Soroban CLI Scripts](#optional-soroban-cli-scripts)
- [Code Ownership and Review Process](#code-ownership-and-review-process)
- [Pull Request Checklist](#pull-request-checklist)
- [Commit Message Conventions](#commit-message-conventions)
- [Reporting Issues](#reporting-issues)

## Prerequisites

Install the following before working on this repository:

| Tool | Purpose | Notes |
|------|---------|-------|
| [Rust](https://rustup.rs/) | Build and test contracts | Version pinned in `rust-toolchain.toml` (currently **1.85.0**) |
| `wasm32-unknown-unknown` target | Compile Soroban WASM | Installed automatically via `rust-toolchain.toml` |
| [Soroban CLI](https://developers.stellar.org/docs/tools/developer-tools/cli) | Deploy, simulate and optimize WASM | Pinned to **21.5.0** in the `Makefile` (see [Toolchain pins](#toolchain-pins)) |

Clone the repository and enter the workspace root:

```bash
git clone https://github.com/Betta-Pay/BettaPay-Contract.git
cd BettaPay-Contract
```

Rustup reads `rust-toolchain.toml` on first `cargo` invocation and installs the correct toolchain and WASM target.

### Toolchain pins

**soroban-cli.** The `Makefile` holds the only copy of the pinned version:

```make
SOROBAN_VERSION := 21.5.0
```

CI installs the CLI through the same Makefile target, so local and CI versions
always match. To install and verify it locally:

```bash
make install_soroban   # cargo install --locked soroban-cli --version 21.5.0
make check_soroban     # fails if `soroban --version` differs from the pin
```

`make optimize` runs `check_soroban` first. On a mismatch it stops with a
message naming both versions, for example
`soroban-cli version mismatch: local 22.0.0, pinned 21.5.0.` To bump the
version, change `SOROBAN_VERSION` and nothing else.

**MSRV.** The minimum supported Rust version is **1.85.0**, the `channel` in
`rust-toolchain.toml`. It is the oldest compiler the workspace is guaranteed to
build and test on, and a dependency bump that needs a newer compiler must raise
it explicitly. The `MSRV` CI job runs the same check you can run locally:

```bash
make msrv   # cargo +1.85.0 check --workspace, then the unit tests
```

When it fails, the cargo error names the crate that no longer compiles.

## Workspace Configuration

This repository is a **Cargo workspace** containing two independently deployable Soroban contracts and a shared library crate. Understanding the config files helps when adding dependencies, running targeted builds, or debugging CI failures.

### Root `Cargo.toml`

The workspace root ties the contracts and shared crate together:

```toml
[workspace]
members = ["settlement_contract", "governance_contract", "bettapay_common"]
resolver = "2"

[workspace.package]
edition = "2021"
license = "MIT"
publish = false

[workspace.dependencies]
soroban-sdk = "21.7.7"
bettapay_common = { path = "bettapay_common" }
```

| Section | Purpose |
|---------|---------|
| `members` | Lists each crate in the workspace |
| `resolver = "2"` | Uses Cargo's dependency resolver v2 (required for edition 2021) |
| `[workspace.package]` | Shared metadata inherited by member crates |
| `[workspace.dependencies]` | Single source of truth for shared dependency versions |

Both contracts reference the SDK with `soroban-sdk = { workspace = true }`, and the shared `bettapay_common` crate with `bettapay_common = { workspace = true }`, so version bumps happen in one place.

### `rust-toolchain.toml`

Pins the Rust toolchain for reproducible builds across local machines and CI:

```toml
[toolchain]
channel = "1.85.0"
targets = ["wasm32-unknown-unknown"]
```

- `channel` — exact Rust version used for compilation and tests
- `targets` — ensures the WASM compilation target is available

### Per-crate `Cargo.toml`

Each contract under `settlement_contract/` and `governance_contract/` is a `cdylib` crate:

```toml
[lib]
crate-type = ["cdylib"]

[dependencies]
soroban-sdk = { workspace = true }

[dev-dependencies]
soroban-sdk = { workspace = true, features = ["testutils"] }
```

- `cdylib` — produces a dynamic library suitable for Soroban WASM output
- `testutils` feature — enabled only in dev-dependencies for in-memory contract tests

### Repository layout

```
BettaPay-Contract/
├── Cargo.toml                  # Workspace root
├── Cargo.lock                  # Locked dependency graph (committed)
├── rust-toolchain.toml         # Pinned Rust + WASM target
├── settlement_contract/        # Merchant registration, fee splits, payment refs
│   ├── Cargo.toml
│   ├── src/lib.rs
│   └── test_snapshots/         # Soroban test snapshot artifacts
├── governance_contract/        # Fee config, anchor registry, system params
│   ├── Cargo.toml
│   ├── src/lib.rs
│   └── test_snapshots/
├── bettapay_common/             # Shared types, events, storage helpers, error codes
│   ├── Cargo.toml
│   └── src/lib.rs
└── scripts/
    ├── deploy_testnet.sh       # Build + deploy both contracts to testnet
    └── simulate.sh             # Local deploy + init for simulation
```

## Getting Started

After cloning, verify your environment:

```bash
# Confirm toolchain (should report 1.85.0)
rustc --version

# Install dependencies and compile host targets
cargo build

# Build WASM (required before first test run — see Testing)
cargo build --target wasm32-unknown-unknown --release

# Run the full test suite
cargo test --workspace --all-targets
```

If `cargo` prompts to install the toolchain, accept — `rust-toolchain.toml` handles the rest.

## Development Workflow

1. **Find or open an issue** — check [open issues](https://github.com/Betta-Pay/BettaPay-Contract/issues) before starting work.
2. **Create a feature branch** from `main`:
   ```bash
   git checkout main
   git pull origin main
   git checkout -b your-name/short-description
   ```
3. **Make focused changes** — keep PRs scoped to a single concern (one contract fix, one feature, or one docs change).
4. **Run local checks** before pushing (see [Testing](#testing) and [Pull Request Checklist](#pull-request-checklist)).
5. **Open a pull request** against `main` with a clear description and test plan.

## Error-Code Numbering Scheme

Error codes across BettaPay contracts are canonically defined and registered in `bettapay_common::error_codes` to avoid numeric drift and cross-contract collisions (issue #963):

- **`1..=99`**: Shared error concepts across contracts (e.g., `AlreadyInitialized`, `Unauthorized`, `SameAdmin`).
- **`200..=299`**: Reserved exclusively for `governance_contract` errors (e.g., `AnchorMissing`, `InvalidParamValue`).
- **`300..=399`**: Reserved exclusively for `settlement_contract` errors (e.g., `MerchantExists`, `PaymentOrphaned`).

When introducing a new error:
1. **Shared concepts**: Add the constant to `bettapay_common/src/error_codes.rs` in the `1..=99` range and include it in `SHARED_CODES`. Use the constant as the discriminant in each contract's error enum.
2. **Contract-specific concepts**: Pick the next unused number in that contract's reserved range (`200..=299` for governance, `300..=399` for settlement).
3. Validate by running `assert_no_code_collisions` to ensure no overlapping discriminants exist.
## Optional: Pre-Commit Hook

Contributors can optionally configure a local pre-commit hook to catch formatting and lint errors before committing and pushing.

### Checks Performed

The hook automatically runs:
- `cargo fmt --all --check`
- `make clippy` (or `cargo clippy --workspace --all-targets --all-features -- -D warnings`)

The hook is scoped to only run when staged changes include Rust source files (`.rs`), ensuring non-Rust commits (such as documentation or configuration updates) remain fast and unblocked.

### Setup Instructions

You can set up the hook using either native Git hooks or the `pre-commit` framework:

**Option 1: Native Git hook (no extra dependencies)**
```bash
git config core.hooksPath .githooks
chmod +x .githooks/pre-commit
```

**Option 2: Using `pre-commit`**
If you have `pre-commit` installed:
```bash
pre-commit install
```

### Skipping the Hook

The hook is strictly optional. If needed, you can bypass the hook using `--no-verify`:
```bash
git commit --no-verify -m "commit message"
```

## Testing

Contract logic is tested with Soroban's in-memory `Env` in each crate's `#[cfg(test)] mod tests` block inside `src/lib.rs`.

### Run all tests

`governance_contract` test compilation embeds the release WASM via `include_bytes!`, so build WASM once before the first test run:

```bash
cargo build --target wasm32-unknown-unknown --release
cargo test --workspace --all-targets
```

Or invoke the Makefile test target, which runs all workspace tests across `settlement_contract`, `governance_contract`, and `bettapay_common` in both debug and release modes:

```bash
make test
```

### Run tests for a single contract

```bash
cargo test -p settlement_contract
cargo test -p governance_contract
```

### Run a specific test by name

```bash
cargo test -p settlement_contract merchant_lifecycle_uses_canonical_topics
```

### Test snapshots

The full snapshot workflow, including intentional-drift review and CI behavior,
is documented in [docs/test-snapshots.md](docs/test-snapshots.md).

Soroban's `Env` test harness writes a JSON snapshot for every `#[test]` under each crate's `test_snapshots/` directory. The path always mirrors the test's Rust module path — keep that in mind when adding or moving test files:

- Tests declared directly inside `#[cfg(test)] mod tests { ... }` (in `src/lib.rs`, or in a crate's `src/tests/mod.rs`) land in `test_snapshots/tests/<test_name>.json`.
- A dedicated test file declared as its own top-level module (`#[cfg(test)] mod foo_tests;`) lands in `test_snapshots/foo_tests/<test_name>.json`. Do not additionally wrap that file's contents in `mod tests { ... }` — that adds a redundant `tests/` segment to the path (`foo_tests/tests/<test_name>.json`) that doesn't match any sibling module and just adds confusion.
- A crate that groups its test files under one `src/tests/` directory (`settlement_contract/src/tests/`) will legitimately see `test_snapshots/tests/<submodule>/<test_name>.json` — that nesting reflects a real `tests::<submodule>` module path, not a layout bug.

If you intentionally change contract behavior that affects emitted events or storage layout, update snapshots as part of your PR (re-run `cargo test --workspace --all-targets` to regenerate them, or `make check_snapshots`) and explain the change in the PR description.

### CI parity

GitHub Actions (`.github/workflows/auto-merge.yml`) runs the contributor gate on every pull request:

```bash
make all
```

This deterministically runs formatting, workspace compilation, Clippy with all
targets and features, workspace tests, a test-snapshot drift check, script
smoke tests, WASM optimization, and the deployed-artifact size check. Run the
same command locally to avoid CI failures.

### Documentation build

The `Docs` CI job builds rustdoc for every crate and fails on any rustdoc
warning, such as a broken intra-doc link. It is a separate check, so a doc
failure never hides test results. Reproduce it locally with:

```bash
make doc
# RUSTDOCFLAGS="-D warnings -A rustdoc::private_intra_doc_links" \
#   cargo doc --workspace --no-deps --document-private-items
```

Private items are documented because the contract modules are private, and the
module docs link to them on purpose.

### Security documentation checks

`scripts/tests/security_docs_test.sh` is a lightweight check that `SECURITY.md`
still documents the vulnerability report template, the report owners, and the
90-day disclosure window, and that `README.md` links to it. Run it after
editing either file:

```bash
bash scripts/tests/security_docs_test.sh
```

## Coverage

The `Workspace coverage` job in `.github/workflows/tests.yml` runs the test
suite across the Cargo workspace with `cargo-llvm-cov` and uploads an LCOV
report and text summary as the `workspace-coverage` workflow artifact. Coverage
is reported in the GitHub Actions run summary as a reviewable baseline figure,
but is not gated by a minimum percentage.

Install `cargo-llvm-cov` and the Rust LLVM tools, then measure coverage locally:

```bash
rustup component add llvm-tools-preview
cargo install cargo-llvm-cov --locked
make coverage
```

The LCOV report is written to `target/coverage/lcov.info`, which is ignored
with the rest of `target/`.

## Dependency auditing

`deny.toml` defines the workspace's advisory, license, banned-dependency, and
source policies. CI runs `cargo deny check` for pull requests alongside
`cargo audit`; an advisory or license-policy failure blocks the CI check.

To reproduce the check locally:

```bash
cargo install cargo-deny --locked
cargo deny check
```

When adding a dependency, run `cargo deny check`. If it introduces a new
license, verify the dependency's license terms and add the SPDX identifier to
the `[licenses].allow` list in `deny.toml` only after review. Do not suppress
an advisory or broaden allowed sources as a workaround for a failed check.

## Building WASM Binaries

Optimized WASM artifacts are required for deployment:

```bash
make optimize
```

Output paths:

- `target/optimized/settlement_contract_opt.wasm`
- `target/optimized/governance_contract_opt.wasm`

Build a single contract:

```bash
cargo build --target wasm32-unknown-unknown --release -p settlement_contract
```

## Optional: Soroban CLI Scripts

Deployment and simulation scripts live in `scripts/` and require the Soroban CLI.

### Simulate locally (testnet RPC)

```bash
bash scripts/simulate.sh
```

Deploys both contracts, initializes admin, and writes contract IDs to `.soroban/` (gitignored).

### Deploy to testnet

```bash
bash scripts/deploy_testnet.sh
```

Both scripts initialize settlement before governance. See
[DEPLOYMENT.md](DEPLOYMENT.md) for the required order, one-shot initialization,
and partial-deployment recovery behavior.

Environment variables (all optional, with defaults for testnet):

| Variable | Default |
|----------|---------|
| `SOROBAN_RPC_URL` | `https://soroban-testnet.stellar.org` |
| `SOROBAN_NETWORK_PASSPHRASE` | `Test SDF Network ; September 2015` |
| `BETTAPAY_IDENTITY` | `bettapay-admin` (deploy script) |
| `SOROBAN_SOURCE` | `bettapay-sim` (simulate script) |

Never commit Soroban identity keys or `.soroban/` directory contents.
Fee split rounding and clamp behavior are documented in
[FEE_ROUNDING.md](FEE_ROUNDING.md).

## Code Ownership and Review Process

Some paths in this repository are cross-cutting: a change there can silently
affect both contracts, or change the process the whole project relies on.
These paths are listed in [`CODEOWNERS`](CODEOWNERS) at the repo root, using
GitHub's [CODEOWNERS syntax](https://docs.github.com/en/repositories/managing-your-repositorys-settings-and-features/customizing-your-repository/about-code-owners).

Currently mapped paths include:

- `/adr/` — Architecture Decision Records
- `bettapay_common/src/constants.rs` and any `**/constants.rs` — shared
  protocol constants (fee bounds, TTL policy, recovery delay) used by both
  contracts
- `/scripts/` and `/Makefile` — deployment, simulation, and CI-support
  tooling
- `CODEOWNERS`, `SECURITY.md`, `CONTRIBUTING.md`, and `.github/workflows/**`
  — repo governance and CI configuration itself

**What this means for contributors:**

- If your PR touches any file under one of the mapped paths, GitHub will
  automatically request review from the listed owner(s) — check the
  "Reviewers" panel on your PR, or run `git diff --name-only main...HEAD`
  against `CODEOWNERS` yourself before opening the PR if you want to know in
  advance.
- A PR that touches an owned path is expected to get sign-off from the
  mapped owner(s) before it merges, in addition to any other review the
  branch protection rules require. This keeps ADRs, shared constants, and
  process/CI files from drifting without someone accountable looking at the
  change.
- If you believe a path should be owned (or the current owner is stale),
  open a PR against `CODEOWNERS` itself — that file is self-owned, so it
  goes through the same review it enforces on everything else.

**Keeping CODEOWNERS honest:** every pattern in `CODEOWNERS` is expected to
resolve to a real file or directory in the repo, and every entry must name
at least one `@`-prefixed owner. Run this locally before pushing:

```bash
bash scripts/check_codeowners.sh
# or, via the Makefile target used by CI:
make check_codeowners
```

This also runs as part of `make all` (the same gate CI runs on every PR), so
a stale or malformed `CODEOWNERS` fails CI rather than rotting silently.

## Pull Request Checklist

Before opening or requesting review on a pull request (targeting `develop`), run the local checks that match active CI (`.github/workflows/tests.yml`, `.github/workflows/clippy.yml`, and `.github/workflows/security.yml`):

```bash
# 1. Formatting and compilation
cargo fmt --all --check
cargo clippy --workspace --all-targets --all-features -- -D warnings

# 2. Build release WASM BEFORE running the full test suite (required by WASM upgrade/integration tests)
cargo build --target wasm32-unknown-unknown --release
cargo test --workspace --all-targets

# 3. Dependency and supply-chain policy
cargo deny check

# 4. Documentation, parity, snapshot, script, and WASM-size gates
bash scripts/tests/tooling_smoke_test.sh
make check_codeowners
make check_interface_parity
make check_storage_docs
make check_constants
make check_snapshots
make docs_check
make wasm_size
```

### Registry & Documentation Sync Rules

- **Error codes:** Any added, renamed, or removed variant in `SettlementError`, `GovernanceError`, or `bettapay_common` must be synchronized with [`docs/ERROR_CODE_REGISTRY.md`](docs/ERROR_CODE_REGISTRY.md) in the same pull request.
- **Event topics:** Any new or modified contract event topic or payload must be documented in [`docs/event-topics.md`](docs/event-topics.md) so off-chain indexers stay aligned.
- **Storage & TTL constants:** Changes to storage keys or TTL constants in `bettapay_common/src/constants.rs` or `settlement_contract/src/policy.rs` must update [`docs/storage-key-ownership.md`](docs/storage-key-ownership.md) and [`docs/STORAGE_AND_TTL.md`](docs/STORAGE_AND_TTL.md).

### Checklist

- [ ] `cargo fmt --all --check` passes (uses checked-in [`rustfmt.toml`](rustfmt.toml))
- [ ] `cargo clippy --workspace --all-targets --all-features -- -D warnings` passes
- [ ] `cargo build --target wasm32-unknown-unknown --release` succeeds before `cargo test --workspace --all-targets`
- [ ] `cargo test --workspace --all-targets` passes
- [ ] `cargo deny check` passes
- [ ] `docs/ERROR_CODE_REGISTRY.md` updated if any error code changed
- [ ] `docs/event-topics.md` updated if any event topic or payload changed
- [ ] `bash scripts/tests/tooling_smoke_test.sh`, `make check_interface_parity`, `make check_storage_docs`, `make check_constants`, `make check_snapshots`, `make docs_check`, and `make wasm_size` pass
- [ ] New behavior has corresponding unit tests and intentional snapshot updates are documented
- [ ] If your change touches a path listed in [`CODEOWNERS`](CODEOWNERS), you've flagged the mapped owner(s)
- [ ] PR targets `develop` and references the related issue (e.g. `Closes #125`)

## Commit Message Conventions

Use concise, descriptive messages in the imperative mood:

```
docs: create CONTRIBUTING.md guide
fix(settlement): reject zero-address admin transfer
test(governance): add fee bps boundary coverage
```

Prefixes: `feat`, `fix`, `test`, `docs`, `refactor`, `chore`, `tooling`.

## Reporting Issues

Use the GitHub issue templates when filing bugs or feature requests:

- **Bug Report** — include reproduction steps, expected vs actual behavior, and environment details (network, Rust/soroban-cli versions, commit hash).
- **Feature Request** — describe the problem, proposed solution, and affected sub-system.

For contract-specific work, select **Smart Contracts (BettaPay-Contract)** in the subsystem dropdown.
