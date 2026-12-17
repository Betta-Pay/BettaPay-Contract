# Mainnet deployment checklist and ceremony runbook

This runbook covers a production deployment of `settlement_contract` and
`governance_contract` to Stellar mainnet, from pre-flight checks to the final
verification. Read [DEPLOYMENT.md](../DEPLOYMENT.md) first: it explains the
required deploy and init order and why a failed run must never be blindly
rerun.

Use this page as a checklist during the ceremony. Every box should be ticked
by the operator and confirmed by a second person before moving on.

## Scripts

The repository ships `scripts/deploy_testnet.sh` and a set of helpers, but it
does **not** contain `deploy_mainnet.sh`, `configure_initial_params.sh` or
`verify_deployment.sh` yet. Until those scripts land, run the steps below by
hand. Each phase is named after the script that will wrap it, so the runbook
stays valid once they exist:

| Phase | Planned script | What to run today |
| --- | --- | --- |
| Deploy and init | `deploy_mainnet.sh` | Steps in [Phase 2](#phase-2-deploy-and-initialize-deploy_mainnetsh) |
| Initial parameters | `configure_initial_params.sh` | Steps in [Phase 3](#phase-3-configure-initial-parameters-configure_initial_paramssh) |
| Verification | `verify_deployment.sh` | `scripts/verify_wasm_hash.sh`, `scripts/check_gov_liveness.sh` and the reads in [Phase 4](#phase-4-verify-the-deployment-verify_deploymentsh) |

Do not run `deploy_testnet.sh` against mainnet. It funds through Friendbot,
generates a hot key when the identity is missing, uses a single admin with
threshold 1, and defaults `RECOVERY_ADDRESS` to the admin.

## Roles

| Role | Who | Notes |
| --- | --- | --- |
| Deployer | One operator key | Pays fees and signs `init` as `deployer`. Holds no admin power afterwards. |
| Admins | N separate people, each on a hardware wallet | Every admin must sign `init`; `threshold` of them sign later admin calls. |
| Recovery address | Cold key or multisig account held apart from the admins | Can start the 7 day recovery and veto scheduled operations. Must never equal an admin. |
| Witness | Second person | Reads back every address, hash and parameter before it is submitted. |

## Phase 0: pre-flight checks

Run these on a clean checkout of the exact release commit.

- [ ] The release commit is tagged and the tag is signed. Record the commit
      hash in the ceremony log.
- [ ] CI is green on that commit: `tests.yml` and `clippy.yml` (fmt, strict
      clippy, tests, snapshot checks).
- [ ] Locally, with the pinned toolchain from `rust-toolchain.toml`:

  ```bash
  make fmt
  make clippy
  make test
  make optimize
  bash scripts/check_wasm_size.sh
  ```

- [ ] `target/optimized/settlement_contract_opt.wasm` and
      `target/optimized/governance_contract_opt.wasm` exist. Record their
      sha256:

  ```bash
  sha256sum target/optimized/*_opt.wasm
  ```

  A second operator builds the same tag on a separate machine and must get
  the same hashes. Do not continue if they differ.
- [ ] The `soroban` CLI version matches the one pinned in the Makefile
      (`make check_soroban`).
- [ ] Network settings point at mainnet and nothing else:

  ```bash
  export SOROBAN_NETWORK_PASSPHRASE="Public Global Stellar Network ; September 2015"
  export SOROBAN_RPC_URL="https://<your mainnet RPC provider>"
  ```

- [ ] The deployer account exists on mainnet and holds enough XLM for two
      uploads, two deploys, two `init` calls and the configuration calls,
      plus a margin.
- [ ] `docs/contract-limits.md`, `docs/PAUSE_EXEMPT_OPERATIONS.md` and
      `docs/recovery-lifecycle.md` have been reviewed against this release.

## Phase 1: key setup

### Hardware wallets

- [ ] Each admin and the recovery holder uses a hardware wallet with the
      Stellar app, or an offline signer. No admin or recovery secret key is
      ever stored on the deploy machine or typed into a terminal.
- [ ] Each holder reads their public key (`G...`) from the device screen. The
      witness compares it with the value in the ceremony log character by
      character.
- [ ] Each admin account is funded on mainnet so it can sign. Accounts that
      do not exist cannot be used as signers.

### Multisig admin set

- [ ] Choose the admin list and threshold. Both contracts require
      `1 <= threshold <= admins.len()`, no duplicates and no zero address.
      For production use at least 2 of 3 so a single lost or compromised key
      can neither block nor control the contract.
- [ ] Write the admin list in a fixed order. Order matters: `admins[0]` is
      the primary admin reported in the `initialized` event.

  ```bash
  export ADMINS='["G...ADMIN1","G...ADMIN2","G...ADMIN3"]'
  export THRESHOLD=2
  export RECOVERY_ADDRESS="G...RECOVERY"
  ```

- [ ] `RECOVERY_ADDRESS` is not in `ADMINS`. Settlement `init` rejects a
      recovery address that is also an admin, and sharing the key would void
      the recovery escape hatch. It also rejects a recovery address that is
      a registered merchant.
- [ ] Use the same admin set, threshold and recovery address for both
      contracts unless the release plan says otherwise.

### Deployer identity

- [ ] Add the deployer to the CLI under a ceremony name, for example
      `bettapay-mainnet-deployer`, backed by a hardware wallet where the CLI
      supports it. Never use `soroban keys generate --fund` on mainnet.

  ```bash
  export BETTAPAY_IDENTITY=bettapay-mainnet-deployer
  export DEPLOYER_ADDRESS="$(soroban keys address "$BETTAPAY_IDENTITY")"
  ```

## Phase 2: deploy and initialize (`deploy_mainnet.sh`)

The order below is mandatory. See [DEPLOYMENT.md](../DEPLOYMENT.md).

1. Deploy settlement and record the contract ID:

   ```bash
   SETTLEMENT_ID="$(soroban contract deploy \
     --wasm target/optimized/settlement_contract_opt.wasm \
     --source-account "$BETTAPAY_IDENTITY" \
     --rpc-url "$SOROBAN_RPC_URL" \
     --network-passphrase "$SOROBAN_NETWORK_PASSPHRASE")"
   ```

2. Deploy governance the same way with
   `target/optimized/governance_contract_opt.wasm` and record
   `GOVERNANCE_ID`.
3. Write both IDs to the ceremony log before doing anything else. If a later
   step fails, these IDs are how you resume; never redeploy to "start over".
4. Initialize settlement. Signature:

   ```text
   init(deployer: Address, admins: Vec<Address>, threshold: u32,
        governance: Address, recovery_address: Address)
   ```

   ```bash
   soroban contract invoke \
     --id "$SETTLEMENT_ID" \
     --source-account "$BETTAPAY_IDENTITY" \
     --rpc-url "$SOROBAN_RPC_URL" \
     --network-passphrase "$SOROBAN_NETWORK_PASSPHRASE" \
     -- init --deployer "$DEPLOYER_ADDRESS" --admins "$ADMINS" \
        --threshold "$THRESHOLD" --governance "$GOVERNANCE_ID" \
        --recovery-address "$RECOVERY_ADDRESS"
   ```

   Every address in `admins` must authorize this call, not only `threshold`
   of them, and `deployer` must authorize it as well. Build the transaction,
   collect an authorization signature from each admin device, then submit.
   If any admin cannot sign, stop: a partial admin set cannot initialize.
5. Initialize governance. Signature:

   ```text
   init(deployer: Address, admins: Vec<Address>, threshold: u32,
        recovery_address: Address)
   ```

   Run the same command against `$GOVERNANCE_ID` without `--governance`.
6. Both calls are one shot. A second call fails with `AlreadyInitialized`. If
   a call's outcome is unclear, check `is_initialized` (Phase 4) before
   retrying anything.

## Phase 3: configure initial parameters (`configure_initial_params.sh`)

All calls below take a `signers` vector as their first argument. It must
contain at least `threshold` admins, and each listed admin must authorize the
call. Settlement admin calls are rejected while the contract is paused (see
`docs/PAUSE_EXEMPT_OPERATIONS.md` for the exceptions).

### Governance

- [ ] Set the protocol fee ceilings:

  ```text
  set_fee_config(signers: Vec<Address>, config: FeeConfig { platform_fee_bps, network_fee_bps })
  ```

- [ ] Set any system parameters the release plan lists with
      `set_system_param(signers, key: Symbol, value: i128)`.
- [ ] Register asset anchors with
      `upsert_anchor(signers, asset: Address, anchor: Address)`.

### Settlement

- [ ] Set the global default rule:

  ```text
  set_default_rule(signers: Vec<Address>, new_rule: SettlementRule {
      platform_fee_bps, network_fee_bps, settlement_delay_ledger, auto_settle })
  ```

  Fee values must sit inside the governance ceilings and within the bounds in
  `docs/contract-limits.md`.
- [ ] Register launch merchants with
      `register_merchant(signers, merchant)`. The merchant must also
      authorize, so collect its signature too.
- [ ] Set per merchant rules where needed with
      `set_settlement_rule(signers, merchant, rule)`.
- [ ] Confirm no payment hits the bootstrap rule: until governance and the
      default rule are set, `store_payment_reference` emits
      `bootstrap_fallback`. See `docs/bootstrap-fallback.md`.

## Phase 4: verify the deployment (`verify_deployment.sh`)

- [ ] On chain Wasm matches the audited build:

  ```bash
  bash scripts/verify_wasm_hash.sh --contract-id "$SETTLEMENT_ID" \
    --wasm target/optimized/settlement_contract_opt.wasm
  bash scripts/verify_wasm_hash.sh --contract-id "$GOVERNANCE_ID" \
    --wasm target/optimized/governance_contract_opt.wasm
  ```

  Exit code 0 means the hashes match. Anything else is a release blocker.
- [ ] Governance answers settlement's reads:
      `bash scripts/check_gov_liveness.sh "$GOVERNANCE_ID"`.
- [ ] Read back state on both contracts and compare with the ceremony log:
      `is_initialized` (true), `get_admin`, `get_threshold`,
      `get_recovery_address`, `get_deployer`, `is_paused` (false),
      `version`, and `supports_interface --version 1`.
- [ ] Settlement only: `get_governance` returns `$GOVERNANCE_ID`,
      `get_default_rule` and `get_effective_rule --merchant <M>` return the
      configured rules, and `get_capabilities` lists the expected flags.
- [ ] Governance only: `get_fee_config` returns the configured ceilings.
- [ ] No operation is pending unexpectedly:
      `bash scripts/list_pending_ops.sh --contract-id "$SETTLEMENT_ID"`.
- [ ] Export the events from deploy to now for each contract with
      `bash scripts/export_events.sh --contract-id <ID> --start-ledger <deploy ledger>`
      and archive them with the ceremony log. You should see exactly one
      `initialized` event per contract.
- [ ] Store a small test payment from a test merchant with
      `store_payment_reference` and read it back with `get_payment_reference`,
      then prune it with `prune_payment` if the release plan requires a clean
      start.

## Phase 5: hand over

- [ ] Publish the two contract IDs, the Wasm hashes and the release tag to
      the backend and frontend teams (see `docs/INTEGRATION_GUIDE.md`).
- [ ] Remove the deployer identity from the deploy machine. It has no admin
      power, but it should not stay on a shared host.
- [ ] Store the ceremony log (IDs, hashes, admin list, threshold, recovery
      address, transaction hashes) in the team's private records.

## If something goes wrong

- **A deploy failed:** nothing was initialized. Deploy again and record the
  new ID; the failed attempt left no usable instance.
- **Settlement init succeeded, governance init failed:** do not redeploy.
  Fix the cause and run governance `init` once against the recorded
  `GOVERNANCE_ID`.
- **Unclear whether an init landed:** call `is_initialized`. Only resume an
  init that is known not to have succeeded.
- **A key was exposed during the ceremony:** if it is an admin key, rotate it
  with `transfer_admin` before going live. If it is the recovery key, replace
  it with `update_recovery_address`. If the admin set itself is lost, follow
  `docs/recovery-lifecycle.md`.
- **Something is wrong after launch:** pause settlement with
  `pause(signers, reason)` (`reason` is a code from 0 to 99) and governance
  with `pause(signers)`, investigate, then `unpause(signers)` on each.
