use soroban_sdk::xdr::ToXdr;
use soroban_sdk::{contractimpl, panic_with_error, Address, BytesN, Env, Map, Symbol, Vec};

use bettapay_common::upgrade::probe_supports_interface;
use bettapay_common::{
    constants::{MAX_PAUSE_REASON, RECOVERY_DELAY_SECONDS, TTL_BUMP_LEDGERS},
    events::{self, AdminTransferred, PendingRecovery},
    storage::{self, CommonDataKey},
};

use crate::errors::SettlementError;
use crate::policy::{
    BOOTSTRAP_DEFAULT_RULE, CURRENT_SCHEMA_VERSION, MAX_CANCEL_ALL_BATCH,
    MAX_SCHEDULED_OPERATION_PAYLOAD_LEN, MAX_TIMELOCK_DELAY_SECONDS, MERCHANT_TTL_BUMP,
    MERCHANT_TTL_THRESHOLD, MIN_TIMELOCK_DELAY_SECONDS, READ_INSTANCE_TTL_BUMP,
    READ_INSTANCE_TTL_THRESHOLD, RULE_TTL_BUMP, RULE_TTL_THRESHOLD, SCHEDULED_OP_TTL_BUMP,
    SCHEDULED_OP_TTL_THRESHOLD, SUPPORTED_INTERFACE_VERSION,
};
use crate::settlement::validate_rule_bounds;
use crate::storage::{
    assert_admin_and_not_paused, assert_governance_changed, assert_governance_reachable,
    assert_not_paused, decrement_pending_operation_count, increment_pending_operation_count,
    is_merchant_registered_and_bump_ttl, is_merchant_registered_internal, read_admins,
    read_fallback_rule, read_governance, read_optional_admins, read_pending_operation_count,
    read_pending_recovery, read_recovery_address, read_rule_or_default, read_schema_version,
    read_threshold, validate_admins_and_threshold, validate_fee_against_governance,
    validate_governance, validate_nonzero_address, verify_admin_auth, write_admins,
};
use crate::types::{DataKey, Operation, ScheduledOp, SettlementRule};
use crate::{SettlementContract, SettlementContractClient};

/// Migration hook keyed to `CURRENT_SCHEMA_VERSION` (issue #984).
///
/// Called by `migrate` once for every version bump, with `from_version` set to
/// the stored version being left behind (so the step converts `from_version`
/// records to `from_version + 1`). `migrate` writes the advanced
/// `SchemaVersion` after each step, so a step only has to convert records.
///
/// A step must be idempotent. To ship a conversion, bump
/// `CURRENT_SCHEMA_VERSION` and add the arm here, e.g.:
///
/// ```ignore
/// if from_version == 1 {
///     migrate_v1_to_v2(env);
/// }
/// ```
///
/// There is no stored-format difference to convert yet, so no step does any
/// work and `migrate` only advances the marker.
fn migrate_step(_env: &Env, from_version: u32) {
    let _ = from_version;
}

/// Validates a recovery address against the separation-of-duties invariant
/// shared by [`init`](SettlementContract::init) and
/// [`update_recovery_address`](SettlementContract::update_recovery_address).
///
/// A recovery address must be non-zero, must not be one of the active `admins`,
/// and must not be a registered merchant. Allowing an admin or merchant to act
/// as the emergency recovery key would let a compromised key drive the recovery
/// veto path, defeating the purpose of a separate recovery address.
fn validate_recovery_address(env: &Env, recovery: &Address, admins: &Vec<Address>) {
    validate_nonzero_address(env, recovery, SettlementError::InvalidRecoveryAddress);
    for i in 0..admins.len() {
        if recovery == &admins.get(i).unwrap() {
            panic_with_error!(env, SettlementError::InvalidRecoveryAddress);
        }
    }
    if is_merchant_registered_internal(env, recovery.clone()) {
        panic_with_error!(env, SettlementError::InvalidRecoveryAddress);
    }
}

/// Advances the stored `SchemaVersion` to `CURRENT_SCHEMA_VERSION`, running
/// `migrate_step` for each version crossed. A no-op when already current.
fn run_migrations(env: &Env) {
    let mut version = read_schema_version(env);
    while version < CURRENT_SCHEMA_VERSION {
        migrate_step(env, version);
        version = version
            .checked_add(1)
            .unwrap_or_else(|| panic_with_error!(env, SettlementError::AmountOverflow));
        env.storage()
            .instance()
            .set(&DataKey::SchemaVersion, &version);
    }
}

#[contractimpl]
impl SettlementContract {
    pub fn supports_interface(_env: Env, version: u32) -> bool {
        version == SUPPORTED_INTERFACE_VERSION
    }

    /// Returns the schema version of the deployed build (`CURRENT_SCHEMA_VERSION`).
    ///
    /// Read-only, callable by anyone, and TTL-neutral: it returns a compile-time
    /// constant, touches no storage and extends no TTL. Operators and monitors
    /// can use it after an upgrade to confirm which build is live.
    ///
    /// # Relation to `supports_interface`
    ///
    /// The two answer different questions and neither replaces the other:
    ///
    /// * `version()` reports the *schema* version this build was compiled with,
    ///   so callers can read it directly without guessing.
    /// * `supports_interface(v)` is the *interface* compatibility probe that
    ///   `upgrade` runs against an incoming Wasm before committing the swap.
    ///
    /// The returned value is the build's constant, not the value persisted in
    /// instance storage; a stored value lagging behind it means `migrate` has
    /// not been run yet.
    pub fn version(_env: Env) -> u32 {
        CURRENT_SCHEMA_VERSION
    }

    /// Returns the named capability flags of this build (issue #986).
    ///
    /// Each key is a feature this build implements (see `CAPABILITY_FLAGS`
    /// for the stable, documented set) and each value is `true`. Clients can
    /// call this once to adapt at runtime instead of probing for optional
    /// features by trial and error.
    ///
    /// Read-only, callable by anyone and TTL-neutral: the map is built from a
    /// compile-time list, touches no storage and extends no TTL. Flags are
    /// per-build, not per-merchant, and cannot be enabled or disabled at
    /// runtime. This is a feature listing only; interface compatibility is
    /// still negotiated through `supports_interface`.
    pub fn get_capabilities(env: Env) -> Map<Symbol, bool> {
        let mut flags = Map::new(&env);
        for name in crate::CAPABILITY_FLAGS {
            flags.set(Symbol::new(&env, name), true);
        }
        flags
    }

    /// Initialize the contract with the given admin address.
    ///
    /// # Auth matrix
    ///
    /// Every address in `admins` must call `require_auth` unconditionally,
    /// even when `threshold < admins.len()` (issue #471).  This is intentional:
    /// unanimous consent at init time prevents a compromised co-signer from
    /// being silently installed without the knowledge of the remaining admins.
    /// Callers must therefore collect signatures from the full `admins` vec,
    /// not just a `threshold`-sized subset.
    ///
    /// | Signer            | Required at init | Required at runtime ops |
    /// |-------------------|-----------------|------------------------|
    /// | `deployer`        | yes (front-run guard) | no                |
    /// | each `admins[i]`  | yes (all of them)     | `threshold` of them |
    /// | `governance`      | no                    | no (read-only addr) |
    /// | `recovery_address`| no                    | no (read-only addr) |
    ///
    /// # Panics
    ///
    /// * [`AlreadyInitialized`](SettlementError::AlreadyInitialized) — if the contract has already been initialized.
    /// * [`ZeroAddress`](SettlementError::ZeroAddress) — if `deployer` is the zero address.
    ///
    /// `deployer` is stored under `DataKey::Deployer` for audit only; no entry
    /// point reads it back.
    ///
    /// # Error precedence
    ///
    /// The `AlreadyInitialized` check runs **before** `deployer.require_auth()`.
    /// A call against an already-initialized contract therefore returns
    /// `AlreadyInitialized` even when the caller cannot authorize, which keeps
    /// the one-shot state observable instead of masking it with `Unauthorized`.
    /// This ordering is intentional and must not be reversed.
    pub fn init(
        env: Env,
        deployer: Address,
        admins: Vec<Address>,
        threshold: u32,
        governance: Address,
        recovery_address: Address,
    ) {
        if env.storage().instance().has(&DataKey::Admin) {
            panic_with_error!(&env, SettlementError::AlreadyInitialized);
        }
        validate_nonzero_address(&env, &deployer, SettlementError::ZeroAddress);
        // Gate initialization to the deployer to prevent front-running (issue #684).
        deployer.require_auth();
        if env.storage().instance().has(&DataKey::Initializing) {
            panic_with_error!(&env, SettlementError::AlreadyInitialized);
        }
        validate_admins_and_threshold(&env, &admins, threshold);

        // Mark init as in-progress before any external call so that a
        // self-recursive governance contract cannot reenter this function.
        env.storage().instance().set(&DataKey::Initializing, &());

        validate_governance(&env, &governance);
        validate_recovery_address(&env, &recovery_address, &admins);
        // All admins must authorize at init (unanimous), not just threshold-many (issue #471).
        for i in 0..admins.len() {
            admins.get(i).unwrap().require_auth();
        }
        env.storage().instance().set(&DataKey::Deployer, &deployer);
        write_admins(&env, &admins, threshold);
        env.storage()
            .instance()
            .set(&DataKey::Governance, &governance);
        env.storage()
            .instance()
            .set(&CommonDataKey::RecoveryAddress, &recovery_address);
        // Seed the pause flag explicitly so a freshly deployed instance always
        // has the complete canonical key set instead of relying on
        // `is_paused`'s `unwrap_or(false)` fallback.
        storage::set_paused(&env, false);

        // Init is complete — remove the in-progress marker.
        env.storage().instance().remove(&DataKey::Initializing);
        env.storage()
            .instance()
            .set(&DataKey::SchemaVersion, &CURRENT_SCHEMA_VERSION);

        // Mirror governance_contract::init: publish a single `initialized`
        // event carrying the primary admin so indexers see parity across both
        // contracts.
        let primary_admin = admins.get(0).unwrap();
        env.events().publish(
            (Symbol::new(&env, events::INITIALIZED_EVENT),),
            primary_admin,
        );
    }

    pub fn is_initialized(env: Env) -> bool {
        env.storage().instance().has(&DataKey::Admin)
    }

    /// Returns the deployer address recorded at `init`.
    ///
    /// # Panics
    ///
    /// * [`NotInitialized`](SettlementError::NotInitialized) — if `init` has not been called.
    pub fn get_deployer(env: Env) -> Address {
        env.storage()
            .instance()
            .get(&DataKey::Deployer)
            .unwrap_or_else(|| panic_with_error!(&env, SettlementError::NotInitialized))
    }

    pub fn get_admin(env: Env) -> Vec<Address> {
        read_admins(&env)
    }

    pub fn get_threshold(env: Env) -> u32 {
        read_threshold(&env)
    }

    pub fn get_governance(env: Env) -> Address {
        read_governance(&env)
    }

    pub fn get_recovery_address(env: Env) -> Address {
        read_recovery_address(&env)
    }

    /// Updates the governance address after validating it.
    ///
    /// # Validation policy (issue #562)
    ///
    /// `new_governance` is validated by `validate_governance` before it is
    /// stored. The timelocked path (`_update_governance`, reached through
    /// [`Operation::UpdateGovernance`]) routes through the **same** function,
    /// so a governance address cannot bypass validation by taking the
    /// scheduled route instead of the direct one. Any change to governance
    /// validation must be made inside `validate_governance` — never inlined in
    /// just one path, or the two paths will drift apart again.
    ///
    /// Both paths also reject `new_governance` when it equals the currently
    /// stored address (`assert_governance_changed`),
    /// so a no-op update cannot emit a redundant `governance_updated` event.
    pub fn update_governance(env: Env, signers: Vec<Address>, new_governance: Address) {
        assert_admin_and_not_paused(&env, &signers);
        validate_governance(&env, &new_governance);
        assert_governance_changed(&env, &new_governance);
        let admin = signers.get(0).unwrap();
        env.storage()
            .instance()
            .set(&DataKey::Governance, &new_governance);
        env.events().publish(
            (Symbol::new(&env, events::GOVERNANCE_UPDATED_EVENT),),
            (admin, new_governance),
        );
    }

    /// Initiates recovery and vetoes every pending scheduled operation.
    ///
    /// Recovery is intentionally the emergency veto path: once the recovery
    /// address authenticates, no operation scheduled under the compromised
    /// admin can execute, including an upgrade or admin transfer.
    pub fn initiate_recovery(env: Env, new_admin: Address) {
        let recovery_address = read_recovery_address(&env);
        recovery_address.require_auth();
        validate_nonzero_address(&env, &new_admin, SettlementError::InvalidAdmin);

        // Issue #468: reject a second initiation while a recovery is already
        // pending — silently overwriting the original target would hide the
        // first recovery address's intent with no distinguishing event.
        if env
            .storage()
            .instance()
            .has(&CommonDataKey::PendingRecovery)
        {
            panic_with_error!(&env, SettlementError::RecoveryAlreadyPending);
        }

        // Use checked_add so a ledger timestamp near `u64::MAX` cannot wrap or
        // produce an untyped arithmetic panic. Surface the same typed error the
        // timelock path uses for an unrepresentable execution time (issue #886).
        let execute_after = env
            .ledger()
            .timestamp()
            .checked_add(RECOVERY_DELAY_SECONDS)
            .unwrap_or_else(|| panic_with_error!(&env, SettlementError::ExecutionDelayTooLong));
        let pending = PendingRecovery {
            new_admin: new_admin.clone(),
            execute_after,
            initiated_by: recovery_address.clone(),
        };
        env.storage()
            .instance()
            .set(&CommonDataKey::PendingRecovery, &pending);
        // The ordinary read bump (`READ_INSTANCE_TTL_BUMP`, ~5.78 days) is
        // shorter than the 7-day `RECOVERY_DELAY_SECONDS`. Extend the instance
        // to the shared 30-day policy so the `PendingRecovery` veto marker
        // cannot be evicted before `execute_recovery` becomes callable.
        env.storage()
            .instance()
            .extend_ttl(TTL_BUMP_LEDGERS, TTL_BUMP_LEDGERS);
        // `PendingRecovery` itself is the veto marker checked by `execute`.
        events::emit_recovery_initiated(&env, &recovery_address, &new_admin, pending.execute_after);
    }

    pub fn cancel_recovery(env: Env, signers: Vec<Address>) {
        // Cancellation policy (issue #560): the pending recovery may be
        // cancelled by the address recorded as `initiated_by` (the recovery
        // address that started it) or by the current admin set meeting the
        // multisig threshold. The admin path is unchanged; the initiator
        // path lets an initiation be undone by the address that made it.
        // Any other caller is refused with `Unauthorized`.
        let pending = read_pending_recovery(&env);
        let cancelled_by_initiator =
            signers.len() == 1 && signers.get(0).unwrap() == pending.initiated_by;
        if cancelled_by_initiator {
            pending.initiated_by.require_auth();
        } else {
            verify_admin_auth(&env, &signers, read_threshold(&env));
        }
        let canceller = signers.get(0).unwrap();
        env.storage()
            .instance()
            .remove(&CommonDataKey::PendingRecovery);
        env.storage()
            .instance()
            .extend_ttl(READ_INSTANCE_TTL_THRESHOLD, READ_INSTANCE_TTL_BUMP);
        events::emit_recovery_cancelled(&env, &canceller);
    }

    pub fn update_recovery_address(env: Env, signers: Vec<Address>, new_recovery: Address) {
        verify_admin_auth(&env, &signers, read_threshold(&env));
        let admin = signers.get(0).unwrap();
        validate_recovery_address(&env, &new_recovery, &read_admins(&env));
        // A no-op update would only emit a redundant `recovery_address_updated`
        // event, so reject an address equal to the stored one (typed error).
        if new_recovery == read_recovery_address(&env) {
            panic_with_error!(&env, SettlementError::InvalidRecoveryAddress);
        }
        if env
            .storage()
            .instance()
            .has(&CommonDataKey::PendingRecovery)
        {
            panic_with_error!(&env, SettlementError::RecoveryDelayActive);
        }
        env.storage()
            .instance()
            .set(&CommonDataKey::RecoveryAddress, &new_recovery);
        env.events().publish(
            (
                Symbol::new(&env, events::RECOVERY_ADDRESS_UPDATED_EVENT),
                new_recovery.clone(),
            ),
            admin,
        );
    }

    /// Completes a pending admin recovery initiated by [`initiate_recovery`](SettlementContract::initiate_recovery).
    ///
    /// # Executor policy
    ///
    /// This method intentionally requires **no authorization** from the caller.
    /// The recovery target was already validated by the recovery address during
    /// `initiate_recovery`, and the 7-day delay (`RECOVERY_DELAY_SECONDS`)
    /// provides a window for the current admin set to cancel via
    /// [`cancel_recovery`](SettlementContract::cancel_recovery).  Once the delay has elapsed, anyone may call
    /// `execute_recovery` — the pending state is consumed atomically, so a
    /// second call will revert with [`SettlementError::RecoveryNotPending`].
    ///
    /// # Admin set reset
    ///
    /// Recovery **does not preserve** the current multisig configuration. It
    /// replaces `admins` with the single-element set `[pending.new_admin]` and
    /// sets `threshold = 1`, collapsing any prior M-of-N set to 1-of-1. A
    /// multisig must be restored afterwards with
    /// [`transfer_admin`](SettlementContract::transfer_admin) from the
    /// recovered admin.
    ///
    /// # Panics
    ///
    /// - [`SettlementError::RecoveryDelayActive`] if the delay window has not
    ///   yet elapsed.
    /// - [`SettlementError::RecoveryNotPending`] if there is no pending
    ///   recovery record in storage.
    pub fn execute_recovery(env: Env) {
        let pending = read_pending_recovery(&env);
        if env.ledger().timestamp() < pending.execute_after {
            panic_with_error!(&env, SettlementError::RecoveryDelayActive);
        }

        let old_admins = read_optional_admins(&env);
        let new_admins = soroban_sdk::vec![&env, pending.new_admin.clone()];
        // Finalize the new admin configuration before consuming the recovery.
        // If validation or writing fails, the pending target remains available.
        write_admins(&env, &new_admins, 1);
        env.storage()
            .instance()
            .remove(&CommonDataKey::PendingRecovery);
        env.storage()
            .instance()
            .extend_ttl(READ_INSTANCE_TTL_THRESHOLD, READ_INSTANCE_TTL_BUMP);
        events::emit_recovery_executed(
            &env,
            &AdminTransferred {
                old_admins,
                new_admins,
            },
        );
    }

    /// Transfers administrative authority to a new set of admins with a new threshold.
    ///
    /// Verifies admin signatures, validates the new admin set and threshold,
    /// enforces admin/merchant exclusivity, writes the new admin configuration,
    /// and emits an [`AdminTransferred`]
    /// event containing the previous `old_admins` set.
    ///
    /// Issue #883: ensures no dead first assignment or shadowed admin binding
    /// remains in `transfer_admin`.
    ///
    /// # Panics
    ///
    /// * [`Unauthorized`](SettlementError::Unauthorized) — if signers lack required threshold.
    /// * [`InvalidThreshold`](SettlementError::InvalidThreshold) — if `new_threshold` is 0 or exceeds `new_admins.len()`.
    /// * [`InvalidAdmin`](SettlementError::InvalidAdmin) — if any new admin is empty, duplicate, zero address, or registered as a merchant.
    /// * [`SameAdmin`](SettlementError::SameAdmin) — if `new_admins` and `new_threshold` match current configuration.
    pub fn transfer_admin(
        env: Env,
        signers: Vec<Address>,
        new_admins: Vec<Address>,
        new_threshold: u32,
    ) {
        verify_admin_auth(&env, &signers, read_threshold(&env));
        validate_admins_and_threshold(&env, &new_admins, new_threshold);

        let old_admins = read_admins(&env);
        let old_threshold = read_threshold(&env);
        if old_admins == new_admins && old_threshold == new_threshold {
            panic_with_error!(&env, SettlementError::SameAdmin);
        }

        // Enforce admin/merchant exclusivity in both directions (issue #692).
        for i in 0..new_admins.len() {
            if is_merchant_registered_internal(&env, new_admins.get(i).unwrap()) {
                panic_with_error!(&env, SettlementError::InvalidAdmin);
            }
        }

        write_admins(&env, &new_admins, new_threshold);
        events::emit_admin_transferred(
            &env,
            &AdminTransferred {
                old_admins,
                new_admins,
            },
        );
    }

    pub fn change_threshold(env: Env, signers: Vec<Address>, new_threshold: u32) {
        let admins = read_admins(&env);
        let current_threshold = read_threshold(&env);
        // Require one more signer than the current threshold to broaden
        // consensus where possible, but cap it at the admin count so an N-of-N
        // multisig (e.g. 2-of-2) can still lower its threshold. Authenticate
        // before validating `new_threshold` so unauthenticated callers cannot
        // probe the admin set or current threshold via validation errors.
        let required_signers = current_threshold.saturating_add(1).min(admins.len());
        verify_admin_auth(&env, &signers, required_signers);

        // Both bounds and no-op checks run only after authentication, so an
        // unauthorized caller always sees `Unauthorized` and cannot probe the
        // admin set or current threshold via validation errors.
        if new_threshold == 0 || new_threshold > admins.len() {
            panic_with_error!(&env, SettlementError::InvalidThreshold);
        }
        if new_threshold == current_threshold {
            panic_with_error!(&env, SettlementError::SameAdmin);
        }
        // Changing the threshold normally requires a majority above the
        // current one (`current_threshold + 1`). When the threshold already
        // equals the admin count (e.g. 2-of-2), no such signer set exists, so
        // that requirement would permanently lock the threshold. Cap it at the
        // admin count: the full admin set can then still change it.
        let required_signers = current_threshold.saturating_add(1).min(admins.len());
        verify_admin_auth(&env, &signers, required_signers);

        env.storage()
            .instance()
            .set(&CommonDataKey::Threshold, &new_threshold);
        // Shared canonical payload `(current_threshold, new_threshold)` — the
        // same shape governance_contract emits for this shared topic, so one
        // indexer decoder works for events from either contract.
        events::emit_threshold_changed(&env, current_threshold, new_threshold);
    }

    pub fn upgrade(env: Env, signers: Vec<Address>, new_wasm_hash: BytesN<32>) {
        verify_admin_auth(&env, &signers, read_threshold(&env));
        let admin = signers.get(0).unwrap();

        // Issue #1101: reject the all-zero hash before probing, matching the
        // timelocked `_upgrade` path. No Wasm exists at that hash, so the
        // probe would only burn compute to reach the same error.
        if new_wasm_hash == BytesN::from_array(&env, &[0; 32]) {
            panic_with_error!(&env, SettlementError::InvalidWasmInterface);
        }

        // Verify the new Wasm supports the required BettaPay interface
        // (version 1) before overwriting the running code. See
        // `bettapay_common::upgrade::probe_supports_interface`.
        if !probe_supports_interface(&env, &new_wasm_hash, 1) {
            panic_with_error!(&env, SettlementError::InvalidWasmInterface);
        }

        // Emit `contract_upgraded` before swapping the executable so every
        // BettaPay upgrade path (direct, timelocked, and governance)
        // publishes it at the same point: after auth and interface
        // validation, immediately before the code swap (issue #473).
        let event_wasm_hash = new_wasm_hash.clone();
        env.events().publish(
            (
                Symbol::new(&env, events::CONTRACT_UPGRADED_EVENT),
                event_wasm_hash,
            ),
            admin,
        );

        env.deployer().update_current_contract_wasm(new_wasm_hash);
    }

    /// Pauses the contract, carrying a bounded machine-readable reason code
    /// (issue #991) so incidents carry an auditable cause.
    ///
    /// # Panics
    ///
    /// * [`AlreadyPaused`](SettlementError::AlreadyPaused) — if the contract is already paused.
    /// * [`InvalidPauseReason`](SettlementError::InvalidPauseReason) — if `reason` exceeds
    ///   `bettapay_common::constants::MAX_PAUSE_REASON`.
    pub fn pause(env: Env, signers: Vec<Address>, reason: u32) {
        verify_admin_auth(&env, &signers, read_threshold(&env));
        if storage::is_paused(&env) {
            panic_with_error!(&env, SettlementError::AlreadyPaused);
        }
        if reason > MAX_PAUSE_REASON {
            panic_with_error!(&env, SettlementError::InvalidPauseReason);
        }
        let admin = signers.get(0).unwrap();
        storage::apply_pause(&env, &admin, reason);
    }

    pub fn unpause(env: Env, signers: Vec<Address>) {
        verify_admin_auth(&env, &signers, read_threshold(&env));
        if !storage::is_paused(&env) {
            panic_with_error!(&env, SettlementError::AlreadyUnpaused);
        }
        let admin = signers.get(0).unwrap();
        storage::apply_unpause(&env, &admin);
    }

    pub fn is_paused(env: Env) -> bool {
        storage::is_paused(&env)
    }

    /// Returns the number of scheduled operations currently pending in the
    /// timelock queue (issue #887).
    ///
    /// Read-only, callable by anyone, and TTL-neutral: it reads a maintained
    /// instance-storage counter and extends no TTL. A fresh contract with an
    /// empty queue returns zero. The counter is incremented by
    /// `schedule` and decremented by
    /// `execute`, `cancel`, and
    /// `cancel_all`.
    ///
    /// Soroban cannot enumerate persistent `ScheduledOperation` keys, so this
    /// query is the canonical queue-depth metric for operators and indexers;
    /// see `docs/scheduled-operation-lifecycle.md`.
    pub fn get_pending_operation_count(env: Env) -> u32 {
        read_pending_operation_count(&env)
    }

    /// Idempotent schema migration entry point.
    ///
    /// Issue #704: ships the schema-version marker (written at `init`) and a
    /// migration entry point so the first real storage migration has a
    /// defined baseline, mirroring governance_contract's `migrate` (issue
    /// #507). There is no existing storage-format difference to convert yet,
    /// so calling `migrate` simply confirms the `SchemaVersion` marker is at
    /// `CURRENT_SCHEMA_VERSION`. It is admin-gated and idempotent: a
    /// contract already at `CURRENT_SCHEMA_VERSION` is a no-op.
    ///
    /// Issue #984: a stored `SchemaVersion` below `CURRENT_SCHEMA_VERSION` is
    /// advanced one version at a time through `migrate_step`, the hook where
    /// real record conversions go. Run it as upgrade, then `migrate`, then
    /// verify (see the Upgrade Process in the crate docs).
    ///
    /// # Panics
    ///
    /// * [`Paused`](SettlementError::Paused) — if the contract is paused.
    /// * Auth failure — if the signers do not satisfy the admin threshold.
    pub fn migrate(env: Env, signers: Vec<Address>) {
        verify_admin_auth(&env, &signers, read_threshold(&env));
        assert_not_paused(&env);
        let admin = signers.get(0).unwrap();

        run_migrations(&env);
        env.events().publish(
            (Symbol::new(&env, events::MIGRATED_EVENT),),
            (admin, CURRENT_SCHEMA_VERSION),
        );
    }

    /// Schedules an administrative operation to be executed after a timelock.
    ///
    /// The entry is created with a 30-day TTL bump ([`SCHEDULED_OP_TTL_BUMP`]),
    /// which comfortably covers the minimum timelock delay
    /// ([`MIN_TIMELOCK_DELAY_SECONDS`]), ensuring that the scheduled
    /// operation remains intact and executable when `execute_at` is reached.
    ///
    /// # Delay Range
    ///
    /// The accepted timelock delay range is `[MIN_TIMELOCK_DELAY_SECONDS, MAX_TIMELOCK_DELAY_SECONDS]`.
    /// A zero delay or any delay below `MIN_TIMELOCK_DELAY_SECONDS` collapses
    /// the timelock boundary and is rejected with
    /// [`ExecutionNotReady`](SettlementError::ExecutionNotReady).
    /// A delay above `MAX_TIMELOCK_DELAY_SECONDS` is rejected with
    /// [`ExecutionDelayTooLong`](SettlementError::ExecutionDelayTooLong).
    ///
    /// # Panics
    ///
    /// * [`Paused`](SettlementError::Paused) — if the contract is currently paused.
    /// * [`Unauthorized`](SettlementError::Unauthorized) — if signers lack admin authority.
    /// * [`ExecutionNotReady`](SettlementError::ExecutionNotReady) — if `execute_in` is 0 or less than `MIN_TIMELOCK_DELAY_SECONDS`.
    /// * [`ExecutionDelayTooLong`](SettlementError::ExecutionDelayTooLong) — if `execute_in` exceeds
    ///   `MAX_TIMELOCK_DELAY_SECONDS` (issue #992).
    /// * [`PayloadTooLarge`](SettlementError::PayloadTooLarge) — if the operation's encoded
    ///   XDR size exceeds `MAX_SCHEDULED_OPERATION_PAYLOAD_LEN` (issue #993).
    /// * [`GovernanceCallFailed`](SettlementError::GovernanceCallFailed) — if the governance
    ///   liveness probe (`get_fee_config`) fails (issue #994). Nothing is written.
    /// * [`OperationAlreadyScheduled`](SettlementError::OperationAlreadyScheduled) — if the operation is already in the queue.
    pub fn schedule(env: Env, signers: Vec<Address>, operation: Operation, execute_in: u64) {
        assert_admin_and_not_paused(&env, &signers);
        let caller = signers.get(0).unwrap();

        // Issue #885: Reject an execute_in of zero with a typed error so no
        // operation can be queued without a timelock, defeating the recovery veto window.
        if execute_in == 0 {
            panic_with_error!(&env, SettlementError::ExecutionNotReady);
        }
        if execute_in < MIN_TIMELOCK_DELAY_SECONDS {
            panic_with_error!(&env, SettlementError::ExecutionNotReady);
        }
        // Issue #992: cap the delay so a scheduled slot cannot be locked
        // arbitrarily far into the future, past the window the scheduled
        // entry's TTL keeps it alive for.
        if execute_in > MAX_TIMELOCK_DELAY_SECONDS {
            panic_with_error!(&env, SettlementError::ExecutionDelayTooLong);
        }

        // Validate scheduled operation arguments at schedule time (issues #810,
        // #811, #1100) so an invalid payload cannot occupy the timelock queue
        // for the full delay and only fail at execute time. Each arm mirrors
        // the validation its `execute` counterpart performs; state-dependent
        // checks (merchant registration, governance ceilings) stay at execute.
        match &operation {
            Operation::TransferAdmin(new_admins, t) => {
                if *t == 0 || *t > new_admins.len() {
                    panic_with_error!(&env, SettlementError::InvalidThreshold);
                }
            }
            Operation::UpdateGovernance(new_gov) => {
                validate_governance(&env, new_gov);
            }
            Operation::RegisterMerchant(merchant) => {
                validate_nonzero_address(&env, merchant, SettlementError::ZeroAddress);
            }
            Operation::SetSettlementRule(merchant, rule) => {
                validate_nonzero_address(&env, merchant, SettlementError::ZeroAddress);
                validate_rule_bounds(&env, rule);
            }
            Operation::SetDefaultRule(rule) => validate_rule_bounds(&env, rule),
            _ => {}
        }

        let operation_xdr = operation.clone().to_xdr(&env);
        // Issue #993: cap the encoded operation size before any write so an
        // oversized payload (e.g. a huge TransferAdmin set) cannot bloat
        // persistent storage under the operation hash.
        if operation_xdr.len() > MAX_SCHEDULED_OPERATION_PAYLOAD_LEN {
            panic_with_error!(&env, SettlementError::PayloadTooLarge);
        }

        // Issue #994: probe governance before anything is written so an
        // unreachable governance surfaces as `GovernanceCallFailed` now,
        // rather than leaving operators with a stuck queue later.
        assert_governance_reachable(&env);

        let op_hash: BytesN<32> = env.crypto().sha256(&operation_xdr).into();
        let key = DataKey::ScheduledOperation(op_hash.clone());

        // The hash only indexes storage; a match on `key` alone does not
        // prove `operation` is what was scheduled. Compare the stored XDR
        // bytes to tell a genuine re-schedule of the same operation (still
        // rejected as a duplicate) apart from two *different* operations
        // whose hashes happen to collide (issue #570).
        if let Some(existing) = env.storage().persistent().get::<_, ScheduledOp>(&key) {
            if existing.operation_xdr == operation_xdr {
                panic_with_error!(&env, SettlementError::OperationAlreadyScheduled);
            }
            panic_with_error!(&env, SettlementError::OperationHashCollision);
        }

        // Issue #886: ensure execute_at computation uses checked_add on
        // env.ledger().timestamp() so arithmetic overflow is impossible.
        let execute_at = env
            .ledger()
            .timestamp()
            .checked_add(execute_in)
            .unwrap_or_else(|| panic_with_error!(&env, SettlementError::ExecutionDelayTooLong));
        env.storage().persistent().set(
            &key,
            &ScheduledOp {
                operation_xdr,
                execute_at,
            },
        );
        env.storage().persistent().extend_ttl(
            &key,
            SCHEDULED_OP_TTL_THRESHOLD,
            SCHEDULED_OP_TTL_BUMP,
        );
        // Issue #887: keep the queue-depth metric in sync with the persistent
        // slot that was just written.
        increment_pending_operation_count(&env);

        env.events().publish(
            (Symbol::new(&env, events::OP_SCHEDULED_EVENT), op_hash),
            (caller, execute_at),
        );
    }

    /// Executes a previously scheduled administrative operation.
    ///
    /// # Execution auth policy (uniform)
    ///
    /// `execute` deliberately performs **no caller authentication** for any
    /// [`Operation`] variant handled below. Authorization is enforced at the
    /// timelock boundary instead: [`schedule`](SettlementContract::schedule) (and
    /// [`cancel`](SettlementContract::cancel)) require admin multisig auth via
    /// `verify_admin_auth` against the stored threshold. Once an operation
    /// has been scheduled by the admins and its timelock delay has elapsed,
    /// execution is intentionally permissionless so any caller can trigger it
    /// (issue #693). This is the single uniform policy for **every** variant
    /// in the `match` below — including `CancelRecovery`, which historically
    /// required primary-admin auth and was normalized to match the rest
    /// (issue #561 / #693). No variant may add its own `require_auth` here;
    /// if the policy ever changes, it must change for all variants at once
    /// and be re-documented on this function.
    ///
    /// # Panics
    ///
    /// * [`Paused`](SettlementError::Paused) — if the contract is currently paused.
    /// * [`OperationNotScheduled`](SettlementError::OperationNotScheduled) — if the operation was not scheduled.
    /// * [`ExecutionNotReady`](SettlementError::ExecutionNotReady) — if the timelock delay has not elapsed.
    /// * [`RecoveryDelayActive`](SettlementError::RecoveryDelayActive) — if a recovery is pending and the operation is
    ///   not `CancelRecovery`.
    ///
    /// # One-shot semantics (issue #888)
    ///
    /// A scheduled operation is single-use. After every readiness and veto
    /// check, `execute` consumes the `DataKey::ScheduledOperation` slot
    /// **before** dispatching to any [`Operation`] arm. No arm can therefore
    /// run while its slot is still queued, and there is no path through the
    /// match that returns to the caller with the entry left behind. A
    /// committed execution can never be replayed: a retry returns
    /// [`OperationNotScheduled`](SettlementError::OperationNotScheduled).
    ///
    /// If an arm traps, Soroban rolls back the whole invocation — including
    /// the removal and any partial effects — so there is no committed state
    /// in which the operation ran but its slot stayed queued. The
    /// [`RecoveryDelayActive`](SettlementError::RecoveryDelayActive) veto is
    /// checked *before* consumption, deliberately keeping vetoed entries
    /// queued until the recovery is resolved.
    pub fn execute(env: Env, executor: Address, operation: Operation) {
        // Shared with `dry_run` (issue #998) so both reject identically.
        let (key, op_hash) = Self::validate_scheduled_execution(&env, &operation);

        // Issue #888: consume the slot before dispatching. Every variant and
        // every outcome below is reached only through this single removal
        // point, so a successful execution is a one-shot transition.
        Self::consume_scheduled_operation(&env, &key);

        match operation {
            Operation::UpdateGovernance(new_gov) => {
                Self::_update_governance(&env, &executor, new_gov)
            }
            Operation::CancelRecovery => Self::_cancel_recovery(&env, &executor),
            Operation::TransferAdmin(new_admins, new_threshold) => {
                Self::_transfer_admin(&env, &executor, new_admins, new_threshold)
            }
            Operation::Upgrade(wasm_hash) => Self::_upgrade(&env, &executor, wasm_hash),
            Operation::RegisterMerchant(merchant) => {
                Self::_register_merchant(&env, &executor, merchant)
            }
            Operation::UnregisterMerchant(merchant) => {
                Self::_unregister_merchant(&env, &executor, merchant)
            }
            Operation::SetSettlementRule(merchant, rule) => {
                Self::_set_settlement_rule(&env, &executor, merchant, rule)
            }
            Operation::ClearSettlementRule(merchant) => {
                Self::_clear_settlement_rule(&env, &executor, merchant)
            }
            Operation::SetDefaultRule(rule) => Self::_set_default_rule(&env, &executor, rule),
        }

        env.events()
            .publish((Symbol::new(&env, events::OP_EXECUTED_EVENT), op_hash), ());
    }

    /// Read-only simulation of `execute` for a scheduled
    /// operation (issue #998).
    ///
    /// Runs the exact same validation as `execute` — pause check, scheduled
    /// lookup, timelock readiness and the recovery veto — and fails with the
    /// same typed errors, but changes nothing: the `ScheduledOperation` entry
    /// is left in place, the queue counter is untouched, no operation arm runs
    /// and no event is emitted. It does not bypass the recovery veto and needs
    /// no authorization, mirroring permissionless `execute`. Success means
    /// `execute` would pass these checks at the current ledger time; it does
    /// not simulate the operation's own effects.
    ///
    /// # Panics
    ///
    /// * [`Paused`](SettlementError::Paused) — if the contract is currently paused.
    /// * [`OperationNotScheduled`](SettlementError::OperationNotScheduled) — if the operation was not scheduled.
    /// * [`ExecutionNotReady`](SettlementError::ExecutionNotReady) — if the timelock delay has not elapsed.
    /// * [`RecoveryDelayActive`](SettlementError::RecoveryDelayActive) — if a recovery is pending and the operation is
    ///   not `CancelRecovery`.
    pub fn dry_run(env: Env, operation: Operation) {
        Self::validate_scheduled_execution(&env, &operation);
    }

    /// Cancels a scheduled administrative operation.
    ///
    /// # Panics
    ///
    /// * [`Paused`](SettlementError::Paused) — if the contract is currently paused.
    /// * [`Unauthorized`](SettlementError::Unauthorized) — if signers lack admin authority.
    /// * [`OperationNotScheduled`](SettlementError::OperationNotScheduled) — if the operation was not scheduled.
    pub fn cancel(env: Env, signers: Vec<Address>, operation: Operation) {
        verify_admin_auth(&env, &signers, read_threshold(&env));
        assert_not_paused(&env);
        let caller = signers.get(0).unwrap();

        let operation_xdr = operation.clone().to_xdr(&env);
        let op_hash: BytesN<32> = env.crypto().sha256(&operation_xdr).into();
        let key = DataKey::ScheduledOperation(op_hash.clone());

        let scheduled: ScheduledOp = env
            .storage()
            .persistent()
            .get(&key)
            .unwrap_or_else(|| panic_with_error!(&env, SettlementError::OperationNotScheduled));

        // A hash match alone doesn't prove this is the operation that was
        // scheduled — see the equivalent check in `execute()` (issue #570).
        if scheduled.operation_xdr != operation_xdr {
            panic_with_error!(&env, SettlementError::OperationNotScheduled);
        }

        Self::consume_scheduled_operation(&env, &key);

        env.events().publish(
            (Symbol::new(&env, events::OP_CANCELLED_EVENT), op_hash),
            caller,
        );
    }

    /// Cancels a bounded batch of pending scheduled operations in one call
    /// (issue #975): an emergency drain for an incident where a compromised
    /// admin has queued work, without one transaction per operation.
    ///
    /// Soroban cannot enumerate persistent `ScheduledOperation` keys, so
    /// callers must supply the explicit `operations` list to cancel — the
    /// same [`Operation`] values originally passed to
    /// `schedule`. Each entry is matched byte-for-byte
    /// against the XDR stored under its hash, exactly like
    /// `cancel` (issue #570), so a hash collision cannot
    /// remove an unrelated pending operation. An entry that is not currently
    /// scheduled, or whose stored XDR does not match, is skipped as a no-op
    /// so a batch cancellation can be retried safely.
    ///
    /// When at least one operation was cancelled, exactly one `op_cancelled`
    /// event is emitted per call, carrying the executor and the number of
    /// operations actually cancelled. A batch that matched no pending
    /// operation emits no event at all, so indexers never see a cancellation
    /// that removed no state.
    ///
    /// # Panics
    ///
    /// * [`Paused`](SettlementError::Paused) — if the contract is currently paused.
    /// * [`Unauthorized`](SettlementError::Unauthorized) — if signers lack admin authority.
    /// * [`BatchTooLarge`](SettlementError::BatchTooLarge) — if `operations` exceeds
    ///   [`MAX_CANCEL_ALL_BATCH`].
    pub fn cancel_all(env: Env, signers: Vec<Address>, operations: Vec<Operation>) -> u32 {
        verify_admin_auth(&env, &signers, read_threshold(&env));
        assert_not_paused(&env);
        let caller = signers.get(0).unwrap();

        if operations.len() > MAX_CANCEL_ALL_BATCH {
            panic_with_error!(&env, SettlementError::BatchTooLarge);
        }

        let mut cancelled: u32 = 0;
        for operation in operations.iter() {
            let operation_xdr = operation.to_xdr(&env);
            let op_hash: BytesN<32> = env.crypto().sha256(&operation_xdr).into();
            let key = DataKey::ScheduledOperation(op_hash);

            if let Some(scheduled) = env.storage().persistent().get::<_, ScheduledOp>(&key) {
                // Same byte-for-byte proof as `cancel()` (issue #570): a hash
                // match alone does not prove `operation` is what was
                // scheduled under that slot.
                if scheduled.operation_xdr == operation_xdr {
                    Self::consume_scheduled_operation(&env, &key);
                    cancelled = cancelled
                        .checked_add(1)
                        .unwrap_or_else(|| panic_with_error!(&env, SettlementError::AmountOverflow));
                }
            }
        }

        if cancelled > 0 {
            env.events().publish(
                (Symbol::new(&env, events::OP_CANCELLED_EVENT),),
                (caller, cancelled),
            );
        }
        cancelled
    }

    // --- Internal Admin Functions ---

    /// Readiness checks shared by `execute` and
    /// `dry_run` (issue #998): not paused, the exact
    /// operation is scheduled (issue #570), its timelock has elapsed, and no
    /// recovery veto applies (issue #501). Read-only: it never touches the
    /// scheduled entry, so `execute` consumes the slot only after this returns.
    ///
    /// Returns the storage key and hash of the scheduled operation.
    fn validate_scheduled_execution(env: &Env, operation: &Operation) -> (DataKey, BytesN<32>) {
        assert_not_paused(env);
        // executor is intentionally not required to authenticate here (permissionless execution after timelock)

        let operation_xdr = operation.clone().to_xdr(env);
        let op_hash: BytesN<32> = env.crypto().sha256(&operation_xdr).into();
        let key = DataKey::ScheduledOperation(op_hash.clone());

        let scheduled: ScheduledOp = env
            .storage()
            .persistent()
            .get(&key)
            .unwrap_or_else(|| panic_with_error!(env, SettlementError::OperationNotScheduled));

        // Guard against a hash collision letting an operation that was never
        // scheduled ride the timelock slot of a different, already-pending
        // one (issue #570).
        if scheduled.operation_xdr != operation_xdr {
            panic_with_error!(env, SettlementError::OperationNotScheduled);
        }

        if env.ledger().timestamp() < scheduled.execute_at {
            panic_with_error!(env, SettlementError::ExecutionNotReady);
        }

        // Recovery veto (issue #501): while a recovery is pending, no
        // scheduled operation may execute except `CancelRecovery` itself.
        // `PendingRecovery` is the veto marker left by `initiate_recovery` —
        // once the recovery address authenticates, operations scheduled under
        // the compromised admin are blocked, including an upgrade or an admin
        // transfer. The check runs before the scheduled key is consumed, so a
        // vetoed operation stays in the queue until the recovery is resolved.
        if env
            .storage()
            .instance()
            .has(&CommonDataKey::PendingRecovery)
            && !matches!(operation, Operation::CancelRecovery)
        {
            panic_with_error!(env, SettlementError::RecoveryDelayActive);
        }

        (key, op_hash)
    }

    /// Consumes a pending `ScheduledOperation` slot.
    ///
    /// Issue #888: this is the single removal point used by `execute`,
    /// `cancel`, and `cancel_all`. Keeping removal in one helper makes the
    /// one-shot transition explicit: a scheduled operation is deleted before
    /// any operation arm can run, so a committed execution cannot leave the
    /// entry available for replay. Issue #887 also updates the queue-depth
    /// counter here so every removal path keeps the metric in sync.
    fn consume_scheduled_operation(env: &Env, key: &DataKey) {
        env.storage().persistent().remove(key);
        decrement_pending_operation_count(env, 1);
    }

    /// Timelocked governance update, reached via [`Operation::UpdateGovernance`]
    /// from `execute`.
    ///
    /// # Validation policy (issue #562)
    ///
    /// Mirrors the direct `update_governance` entry point exactly: the new
    /// address must pass [`validate_governance`] and must differ from the
    /// stored address ([`assert_governance_changed`])
    /// before it is stored. Both paths intentionally share these helpers so
    /// the scheduled path can never enforce a weaker (or different) check
    /// than the direct path.
    fn _update_governance(env: &Env, executor: &Address, new_governance: Address) {
        assert_not_paused(env);
        validate_governance(env, &new_governance);
        assert_governance_changed(env, &new_governance);
        env.storage()
            .instance()
            .set(&DataKey::Governance, &new_governance);
        env.events().publish(
            (Symbol::new(env, events::GOVERNANCE_UPDATED_EVENT),),
            (executor, new_governance),
        );
    }

    fn _cancel_recovery(env: &Env, executor: &Address) {
        if !env
            .storage()
            .instance()
            .has(&CommonDataKey::PendingRecovery)
        {
            panic_with_error!(env, SettlementError::RecoveryNotPending);
        }
        env.storage()
            .instance()
            .remove(&CommonDataKey::PendingRecovery);
        events::emit_recovery_cancelled(env, executor);
    }

    /// Timelocked counterpart of [`transfer_admin`](Self::transfer_admin).
    ///
    /// Shares the direct path's validation policy, including the no-op guard:
    /// an identical admin set and threshold is rejected with
    /// [`SameAdmin`](SettlementError::SameAdmin) instead of writing unchanged
    /// state and emitting a misleading `admin_transferred` event.
    fn _transfer_admin(
        env: &Env,
        _executor: &Address,
        new_admins: Vec<Address>,
        new_threshold: u32,
    ) {
        validate_admins_and_threshold(env, &new_admins, new_threshold);

        let old_admins = read_admins(env);
        let old_threshold = read_threshold(env);
        if old_admins == new_admins && old_threshold == new_threshold {
            panic_with_error!(env, SettlementError::SameAdmin);
        }

        // Enforce admin/merchant exclusivity in both directions (issue #692).
        for i in 0..new_admins.len() {
            if is_merchant_registered_internal(env, new_admins.get(i).unwrap()) {
                panic_with_error!(env, SettlementError::InvalidAdmin);
            }
        }
        write_admins(env, &new_admins, new_threshold);
        events::emit_admin_transferred(
            env,
            &AdminTransferred {
                old_admins,
                new_admins,
            },
        );
    }

    fn _upgrade(env: &Env, executor: &Address, new_wasm_hash: BytesN<32>) {
        if new_wasm_hash == soroban_sdk::BytesN::from_array(env, &[0; 32]) {
            panic_with_error!(env, SettlementError::InvalidWasmInterface);
        }

        assert_not_paused(env);
        if !probe_supports_interface(env, &new_wasm_hash, crate::SUPPORTED_INTERFACE_VERSION) {
            panic_with_error!(env, SettlementError::InvalidWasmInterface);
        }
        env.events().publish(
            (
                Symbol::new(env, events::CONTRACT_UPGRADED_EVENT),
                new_wasm_hash.clone(),
            ),
            executor,
        );
        env.deployer().update_current_contract_wasm(new_wasm_hash);
    }

    /// Internal method to register a merchant.
    ///
    /// # Merchant auth policy note (issue #809)
    ///
    /// The direct registration path ([`register_merchant`](crate::SettlementContract::register_merchant))
    /// requires `merchant.require_auth()` to ensure explicit merchant consent.
    /// In contrast, this timelocked execution path deliberately does not require
    /// merchant authorization because `execute` is permissionless once the
    /// timelock delay has elapsed. This gap is documented as an accepted risk
    /// pending a protocol-wide policy decision.
    ///
    /// # Panics
    ///
    /// * [`Paused`](SettlementError::Paused) — if the contract is currently paused.
    /// * [`ZeroAddress`](SettlementError::ZeroAddress) — if the provided merchant address is the zero address.
    /// * [`InvalidAdmin`](SettlementError::InvalidAdmin) — if attempting to register an admin as a merchant.
    /// * [`MerchantExists`](SettlementError::MerchantExists) — if the merchant is already registered.
    fn _register_merchant(env: &Env, executor: &Address, merchant: Address) {
        assert_not_paused(env);
        validate_nonzero_address(env, &merchant, SettlementError::ZeroAddress);

        // Prevent an admin from being registered as a merchant
        let admins = read_admins(env);
        for i in 0..admins.len() {
            if admins.get(i).unwrap() == merchant {
                panic_with_error!(env, SettlementError::InvalidAdmin);
            }
        }

        let key = DataKey::Merchant(merchant.clone());
        if env.storage().persistent().has(&key) {
            panic_with_error!(env, SettlementError::MerchantExists);
        }

        env.storage().persistent().set(&key, &());
        env.storage()
            .persistent()
            .extend_ttl(&key, MERCHANT_TTL_THRESHOLD, MERCHANT_TTL_BUMP);

        // Remove any ArchivedMerchant tombstone from a prior registration so
        // the re-registered merchant can read new payment records (issue #685).
        let archived_key = DataKey::ArchivedMerchant(merchant.clone());
        env.storage().persistent().remove(&archived_key);

        env.events().publish(
            (
                Symbol::new(env, events::MERCHANT_REGISTERED_EVENT),
                merchant,
            ),
            executor,
        );
    }

    /// Internal method to unregister a merchant.
    ///
    /// # Panics
    ///
    /// * [`Paused`](SettlementError::Paused) — if the contract is currently paused.
    /// * [`MerchantMissing`](SettlementError::MerchantMissing) — if the merchant is not currently registered.
    fn _unregister_merchant(env: &Env, executor: &Address, merchant: Address) {
        assert_not_paused(env);

        let key = DataKey::Merchant(merchant.clone());
        if !env.storage().persistent().has(&key) {
            panic_with_error!(env, SettlementError::MerchantMissing);
        }

        env.storage().persistent().remove(&key);

        // Orphan the merchant's payment history, matching the direct
        // unregister_merchant path (issue #490).
        let archived_key = DataKey::ArchivedMerchant(merchant.clone());
        env.storage().persistent().set(&archived_key, &());
        env.storage().persistent().extend_ttl(
            &archived_key,
            MERCHANT_TTL_THRESHOLD,
            MERCHANT_TTL_BUMP,
        );

        let rule_key = DataKey::Rule(merchant.clone());
        let old_rule: Option<SettlementRule> = env.storage().persistent().get(&rule_key);
        if let Some(old_rule) = old_rule {
            env.storage().persistent().remove(&rule_key);
            // Same canonical event shape as clear_settlement_rule (issue #491).
            // Use the shared fallback chain (default → governance → bootstrap)
            // so the event matches the rule that will actually govern the next
            // payment (issue #689).
            let fallback = read_fallback_rule(env);
            events::emit_settlement_rule_cleared(env, &merchant, executor, &old_rule, &fallback);
        }

        env.events().publish(
            (
                Symbol::new(env, events::MERCHANT_UNREGISTERED_EVENT),
                merchant,
            ),
            executor,
        );
    }

    fn _set_settlement_rule(
        env: &Env,
        executor: &Address,
        merchant: Address,
        rule: SettlementRule,
    ) {
        assert_not_paused(env);

        // Local checks are free, so run them before the cross-contract
        // governance ceiling check: invalid input is rejected without paying
        // for the round-trip (issue #799). This matches the direct
        // `set_settlement_rule` ordering.
        if !is_merchant_registered_and_bump_ttl(env, merchant.clone()) {
            panic_with_error!(env, SettlementError::MerchantMissing);
        }
        validate_rule_bounds(env, &rule);
        validate_fee_against_governance(env, &rule);

        let prev = env
            .storage()
            .persistent()
            .get::<_, SettlementRule>(&DataKey::Rule(merchant.clone()))
            .unwrap_or_else(|| read_rule_or_default(env, merchant.clone()));

        let key = DataKey::Rule(merchant.clone());
        env.storage().persistent().set(&key, &rule);
        env.storage()
            .persistent()
            .extend_ttl(&key, RULE_TTL_THRESHOLD, RULE_TTL_BUMP);

        env.events().publish(
            (
                Symbol::new(env, events::SETTLEMENT_RULE_UPDATED_EVENT),
                merchant,
            ),
            (executor, prev, rule),
        );
    }

    fn _clear_settlement_rule(env: &Env, executor: &Address, merchant: Address) {
        assert_not_paused(env);

        let key = DataKey::Rule(merchant.clone());
        let removed = env
            .storage()
            .persistent()
            .get::<_, SettlementRule>(&key)
            .unwrap_or_else(|| panic_with_error!(env, SettlementError::MerchantRuleNotSet));

        env.storage().persistent().remove(&key);

        // Match `clear_settlement_rule` and `unregister_merchant`: resolve the
        // fallback without bumping the removed rule's TTL and emit through the
        // shared helper so indexers see an identical payload (issue #689/#491).
        let fallback = read_fallback_rule(env);
        events::emit_settlement_rule_cleared(env, &merchant, executor, &removed, &fallback);
    }

    fn _set_default_rule(env: &Env, executor: &Address, new_rule: SettlementRule) {
        assert_not_paused(env);

        // Local range checks run before the cross-contract governance ceiling
        // check (issue #803), mirroring the direct `set_default_rule` path.
        validate_rule_bounds(env, &new_rule);
        validate_fee_against_governance(env, &new_rule);

        let prev = env
            .storage()
            .instance()
            .get::<_, SettlementRule>(&DataKey::DefaultRule)
            .unwrap_or(BOOTSTRAP_DEFAULT_RULE);

        env.storage()
            .instance()
            .set(&DataKey::DefaultRule, &new_rule);

        env.events().publish(
            (Symbol::new(env, events::DEFAULT_RULE_UPDATED_EVENT),),
            (executor, prev, new_rule),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::{DEFAULT_TIMELOCK_DELAY_SECONDS, MAX_SETTLEMENT_DELAY_LEDGER};
    use crate::tests::setup;
    use crate::SettlementContractClient;
    use soroban_sdk::testutils::storage::Persistent as _;
    use soroban_sdk::testutils::{Address as _, Ledger};

    #[test]
    fn scheduled_op_survives_until_execute_at() {
        let (env, client, admins, _merchant) = setup();
        let new_admin = Address::generate(&env);
        let new_admins = soroban_sdk::vec![&env, new_admin.clone()];
        let operation = Operation::TransferAdmin(new_admins.clone(), 1);

        client.schedule(&admins, &operation, &DEFAULT_TIMELOCK_DELAY_SECONDS);

        let operation_xdr = operation.clone().to_xdr(&env);
        let op_hash: BytesN<32> = env.crypto().sha256(&operation_xdr).into();
        let key = DataKey::ScheduledOperation(op_hash);

        // Ensure the contract instance stays alive across the 7-day ledger advancement
        env.as_contract(&client.address, || {
            env.storage()
                .instance()
                .extend_ttl(SCHEDULED_OP_TTL_BUMP, SCHEDULED_OP_TTL_BUMP);
        });

        // Advance 7 days (both timestamp and sequence number)
        let ledgers_7d = 7 * crate::LEDGERS_PER_DAY;
        env.ledger().with_mut(|ledger| {
            ledger.timestamp += DEFAULT_TIMELOCK_DELAY_SECONDS;
            ledger.sequence_number += ledgers_7d;
        });

        // The op entry's 30-day initial TTL bump must keep it alive at execute_at
        let remaining_ttl = env.as_contract(&client.address, || {
            assert!(env.storage().persistent().has(&key));
            env.storage().persistent().get_ttl(&key)
        });
        assert!(
            remaining_ttl >= SCHEDULED_OP_TTL_BUMP - ledgers_7d,
            "scheduled operation TTL must remain intact at execute_at"
        );

        // Execution succeeds at execute_at with TTL intact
        client.execute(&admins.get(0).unwrap(), &operation);
        assert_eq!(client.get_admin(), new_admins);
    }

    #[test]
    fn timelocked_register_skips_merchant_auth() {
        let (env, client, admins, _merchant) = setup();
        let new_merchant = Address::generate(&env);
        let operation = Operation::RegisterMerchant(new_merchant.clone());

        client.schedule(&admins, &operation, &DEFAULT_TIMELOCK_DELAY_SECONDS);

        // Advance 7 days
        env.ledger()
            .with_mut(|ledger| ledger.timestamp += DEFAULT_TIMELOCK_DELAY_SECONDS);

        // Clear mock auths so any require_auth fails
        env.set_auths(&[]);
        let executor = Address::generate(&env);

        // Execution succeeds without merchant auth, documenting the gap (issue #809)
        client.execute(&executor, &operation);
        assert!(client.is_merchant_registered(&new_merchant));
    }

    #[test]
    fn cannot_schedule_transfer_admin_with_zero_threshold() {
        let (env, client, admins, _merchant) = setup();
        let new_admin = Address::generate(&env);
        let new_admins = soroban_sdk::vec![&env, new_admin];
        let operation = Operation::TransferAdmin(new_admins, 0);

        let result = client.try_schedule(&admins, &operation, &DEFAULT_TIMELOCK_DELAY_SECONDS);
        assert_eq!(
            result.unwrap_err().unwrap(),
            SettlementError::InvalidThreshold.into()
        );
    }

    #[test]
    fn cannot_schedule_set_settlement_rule_with_invalid_delay() {
        let (_env, client, admins, merchant) = setup();
        let mut invalid_rule = BOOTSTRAP_DEFAULT_RULE;
        invalid_rule.settlement_delay_ledger = MAX_SETTLEMENT_DELAY_LEDGER + 1;
        let operation = Operation::SetSettlementRule(merchant, invalid_rule);

        let result = client.try_schedule(&admins, &operation, &DEFAULT_TIMELOCK_DELAY_SECONDS);
        assert_eq!(
            result.unwrap_err().unwrap(),
            SettlementError::InvalidSettlementDelay.into()
        );
    }

    #[test]
    fn change_threshold_allows_2_of_2_to_lower_to_1() {
        let env = Env::default();
        env.mock_all_auths();
        let a1 = Address::generate(&env);
        let a2 = Address::generate(&env);
        let admins = soroban_sdk::vec![&env, a1.clone(), a2.clone()];
        let recovery = Address::generate(&env);
        let governance = crate::tests::register_governance(&env);
        let contract_id = env.register_contract(None, SettlementContract);
        let client = SettlementContractClient::new(&env, &contract_id);
        let deployer = Address::generate(&env);
        client.init(&deployer, &admins, &2, &governance, &recovery);

        assert_eq!(client.get_threshold(), 2);
        // 2-of-2 set lowers threshold to 1 with 2 signers
        client.change_threshold(&admins, &1);
        assert_eq!(client.get_threshold(), 1);
    }

    #[test]
    fn change_threshold_requires_full_admin_set_for_1_of_2() {
        let env = Env::default();
        env.mock_all_auths();
        let a1 = Address::generate(&env);
        let a2 = Address::generate(&env);
        let admins = soroban_sdk::vec![&env, a1.clone(), a2.clone()];
        let recovery = Address::generate(&env);
        let governance = crate::tests::register_governance(&env);
        let contract_id = env.register_contract(None, SettlementContract);
        let client = SettlementContractClient::new(&env, &contract_id);
        let deployer = Address::generate(&env);
        client.init(&deployer, &admins, &1, &governance, &recovery);

        assert_eq!(client.get_threshold(), 1);
        // A 1-of-2 set still needs current_threshold + 1 = 2 signers.
        let one_signer = soroban_sdk::vec![&env, a1.clone()];
        assert!(client.try_change_threshold(&one_signer, &2).is_err());

        client.change_threshold(&admins, &2);
        assert_eq!(client.get_threshold(), 2);
    }

    #[test]
    fn change_threshold_rejects_sub_threshold_signers() {
        let env = Env::default();
        env.mock_all_auths();
        let a1 = Address::generate(&env);
        let a2 = Address::generate(&env);
        let admins = soroban_sdk::vec![&env, a1.clone(), a2.clone()];
        let recovery = Address::generate(&env);
        let governance = crate::tests::register_governance(&env);
        let contract_id = env.register_contract(None, SettlementContract);
        let client = SettlementContractClient::new(&env, &contract_id);
        let deployer = Address::generate(&env);
        client.init(&deployer, &admins, &2, &governance, &recovery);

        let one_signer = soroban_sdk::vec![&env, a1.clone()];
        // 1 signer for threshold 2 must fail
        let res = client.try_change_threshold(&one_signer, &1);
        assert!(res.is_err());
    }
}
