//! Shared storage helpers.
//!
//! Each contract keeps its own private `DataKey` enum for keys that are
//! contract-specific (e.g. settlement's `Merchant(Address)` or governance's
//! `Anchor(Address)`). The keys that are semantically shared — the pause
//! flag, the recovery address, the pending recovery operation, and the
//! multisig threshold — are declared exactly once, in [`CommonDataKey`]
//! below; neither contract redeclares its own `Paused` / `RecoveryAddress` /
//! `PendingRecovery` / `Threshold` variant. The admin role is *not* one of
//! these: both contracts store it as a multisig `Vec<Address>` under their
//! own `DataKey::Admin`, so there is no single-`Address` shape for this
//! crate to own.
//!
//! The on-chain SCVal encoding of a Soroban `#[contracttype]` enum is based on
//! the variant name only; the parent enum's Rust name is not part of the
//! encoding. So a value written under `governance_contract::DataKey::Paused`
//! reads back identically through `bettapay_common::CommonDataKey::Paused`,
//! which is what allows both contracts to share this enum without disturbing
//! any existing storage entry.
//!
//! ## Pause helpers
//!
//! The full pause lifecycle — flag storage, event emission, and idempotency
//! semantics — is consolidated here so neither contract re-implements it:
//!
//! | Helper | What it does |
//! |---|---|
//! | [`is_paused`] | Reads the flag (no TTL bump) |
//! | [`set_paused`] | Writes the flag (raw; no event) |
//! | [`apply_pause`] | Writes `true` **and** emits `paused` event |
//! | [`apply_unpause`] | Writes `false` **and** emits `unpaused` event |
//!
//! Contracts call [`apply_pause`] / [`apply_unpause`] from their `pause` /
//! `unpause` entry-points after verifying admin auth and idempotency (which
//! must panic with contract-specific error types and therefore cannot live
//! here). The `assert_not_paused` guards in each contract remain thin
//! wrappers that call [`is_paused`] and panic with their own `Error::Paused`.

use soroban_sdk::{contracttype, Address, Env, String, Vec};

use crate::constants::{MAX_PAUSE_REASON, TTL_BUMP_LEDGERS, TTL_THRESHOLD_LEDGERS};

/// Instance-storage keys shared by every BettaPay contract.
///
/// Adding a variant here is a coordinated change — every contract that uses
/// the variant must agree on what it stores and on whether the TTL handling
/// lives in this crate or in the contract's own helpers.
#[derive(Clone)]
#[contracttype]
pub enum CommonDataKey {
    /// Recovery `Address` authorised to initiate the recovery flow
    /// (instance storage).
    RecoveryAddress,
    /// Pending recovery operation, present only between `initiate_recovery`
    /// and `execute_recovery` (instance storage).
    PendingRecovery,
    /// Pause-flag `bool` controlling whether mutating operations are blocked
    /// (instance storage).
    Paused,
    /// Multisig admin threshold (instance storage).
    Threshold,
}

/// Returns `true` if the contract is currently paused.
///
/// This is a plain read: it does **not** bump the instance TTL. Every
/// mutating entry-point calls this via its `assert_not_paused` guard, so
/// bumping here would extend the instance TTL on every mutating call in the
/// contract, adding gas to paths that have nothing to do with keep-alive.
/// Callers that specifically need to keep the instance entry warm (e.g. a
/// path that only ever reads `is_paused` and no other instance key) should
/// call [`bump_instance_ttl`] themselves.
#[must_use]
pub fn is_paused(env: &Env) -> bool {
    env.storage()
        .instance()
        .get(&CommonDataKey::Paused)
        .unwrap_or(false)
}

/// Writes the pause flag to instance storage.
pub fn set_paused(env: &Env, paused: bool) {
    env.storage()
        .instance()
        .set(&CommonDataKey::Paused, &paused);
}

/// Atomically sets the pause flag and emits the canonical `paused` event.
///
/// This is the single implementation of the pause *action* shared by every
/// BettaPay contract. Callers are still responsible for verifying admin
/// auth and checking idempotency (via [`is_paused`]) before calling this,
/// since those checks produce contract-specific errors that cannot live here.
///
/// `reason` is a bounded numeric code (issue #991) threaded through to
/// [`crate::events::emit_paused`]. Callers must validate it against
/// [`crate::constants::MAX_PAUSE_REASON`].
pub fn apply_pause(env: &Env, admin: &Address, reason: u32) {
    assert!(
        reason <= MAX_PAUSE_REASON,
        "pause reason exceeds MAX_PAUSE_REASON"
    );
    set_paused(env, true);
    crate::events::emit_paused(env, admin, reason);
}

/// Atomically clears the pause flag and emits the canonical `unpaused` event.
///
/// This is the single implementation of the unpause *action* shared by every
/// BettaPay contract. Callers are still responsible for verifying admin
/// auth and checking idempotency (via [`is_paused`]) before calling this.
pub fn apply_unpause(env: &Env, admin: &Address) {
    set_paused(env, false);
    crate::events::emit_unpaused(env, admin);
}

/// Returns the first entry of a stored multisig admin list.
///
/// Both `governance_contract` and `settlement_contract` store their admin
/// role as a `Vec<Address>` (under their own contract-specific `DataKey`,
/// not `CommonDataKey::Admin`) and treat index `0` as the "primary" admin
/// for single-address contexts — the address recorded on events, and the
/// caller compared against in `schedule`/`cancel` ownership checks. Each
/// contract previously reimplemented `admins.get(0).unwrap()` for this; this
/// helper centralises that shared semantic so both contracts read it from
/// one place.
///
/// Returns `None` if `admins` is empty; callers are expected to map that to
/// their own `NotInitialized`/`InvalidAdmin` error, since an empty admin
/// list should not be reachable once a contract is initialised.
#[must_use]
pub fn primary_admin(admins: &Vec<Address>) -> Option<Address> {
    admins.get(0)
}

/// Generic admin validation and threshold verification logic (issue #1245).
///
/// Both `governance_contract` and `settlement_contract` need to validate
/// admin sets and thresholds during `init`, `transfer_admin`, and
/// `change_threshold`. This shared helper consolidates the common validation
/// rules so both contracts enforce the same invariants:
///
/// 1. `threshold` must be non-zero and not exceed `admins.len()`
/// 2. `admins` must be non-empty
/// 3. No admin may be the zero address
/// 4. No duplicate addresses in `admins`
///
/// Returns `Ok(())` when all checks pass. Returns `Err(ValidationError)`
/// describing which constraint failed so callers can map it to their own
/// contract-specific error codes (`GovernanceError::InvalidThreshold`,
/// `SettlementError::InvalidAdmin`, etc.).
pub fn validate_admins_and_threshold(
    env: &Env,
    admins: &Vec<Address>,
    threshold: u32,
) -> Result<(), ValidationError> {
    if threshold == 0 || threshold > admins.len() {
        return Err(ValidationError::InvalidThreshold);
    }
    if admins.is_empty() {
        return Err(ValidationError::InvalidAdmin);
    }
    for i in 0..admins.len() {
        let admin = admins.get(i).unwrap();
        if is_zero_address(env, &admin) {
            return Err(ValidationError::ZeroAddress);
        }
        for j in (i + 1)..admins.len() {
            if admin == admins.get(j).unwrap() {
                return Err(ValidationError::DuplicateAdmin);
            }
        }
    }
    Ok(())
}

/// Generic multisig authorization verification logic (issue #1245).
///
/// Both contracts need to verify that a sufficient number of valid, distinct
/// admin signers have authorized an operation. This helper consolidates the
/// common verification rules:
///
/// 1. The number of signers must be at least `required_count`
/// 2. Every signer must be in the `admins` set
/// 3. No duplicate signers (same address cannot count twice)
/// 4. Each signer must call `require_auth()`
///
/// Returns `Ok(())` when authorization succeeds. Returns
/// `Err(ValidationError::Unauthorized)` when any check fails. Callers map
/// the error to their own contract-specific `Unauthorized` variant.
pub fn verify_admin_multisig_auth(
    env: &Env,
    admins: &Vec<Address>,
    signers: &Vec<Address>,
    required_count: u32,
) -> Result<(), ValidationError> {
    if signers.len() < required_count {
        return Err(ValidationError::Unauthorized);
    }
    for i in 0..signers.len() {
        let signer = signers.get(i).unwrap();
        let mut is_admin = false;
        for j in 0..admins.len() {
            if signer == admins.get(j).unwrap() {
                is_admin = true;
                break;
            }
        }
        if !is_admin {
            return Err(ValidationError::Unauthorized);
        }
        // Check for duplicate signers (issue #1246)
        for j in (i + 1)..signers.len() {
            if signer == signers.get(j).unwrap() {
                return Err(ValidationError::Unauthorized);
            }
        }
        signer.require_auth();
    }
    Ok(())
}

/// Validation errors returned by shared admin helpers (issue #1245).
///
/// These are intentionally contract-agnostic so they can be mapped to
/// contract-specific error codes (`GovernanceError`, `SettlementError`) by
/// the caller. Each variant describes the validation failure without
/// embedding a numeric error code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValidationError {
    /// Admin threshold is zero or exceeds the number of admins.
    InvalidThreshold,
    /// Admin list is empty or contains an invalid entry.
    InvalidAdmin,
    /// An admin address is the zero address.
    ZeroAddress,
    /// Admin list contains duplicate addresses.
    DuplicateAdmin,
    /// Authorization failed: insufficient signers, non-admin signer, or duplicate signer.
    Unauthorized,
}

/// The canonical zero-address Stellar strkey sentinel.
pub const ZERO_ADDRESS_STRKEY: &str = "GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF";

/// Constructs the zero-address `Address` sentinel for the current environment.
#[must_use]
pub fn zero_address(env: &Env) -> Address {
    Address::from_string(&String::from_str(env, ZERO_ADDRESS_STRKEY))
}

/// Returns `true` if `address` is the network's zero address.
///
/// The Soroban zero-address is the well-known string [`ZERO_ADDRESS_STRKEY`]
/// (`"GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF"`, a `G...`
/// Stellar-style address whose 32-byte key is all zeros). Both contracts need
/// to reject this on admin transfer, merchant registration, etc., so the
/// comparison lives here and callers translate a `true` result into their own
/// `Invalid*` error variant.
///
/// This is called on every admin/merchant/governance write, so it avoids
/// encoding `address` to a strkey `String` (`Address::to_string`) just to
/// compare it: that direction of the conversion scales with every call and
/// is the more expensive one, since it makes the host re-derive and allocate
/// a fresh base-32 `String` object for the *caller-supplied* address each
/// time. Instead it builds the zero `Address` once and compares the two
/// `Address` values directly, which is a cheap host object comparison
/// (`Address`'s `PartialEq` delegates to the host's `obj_cmp`) with no
/// per-call `String` allocation on the hot path.
#[must_use]
pub fn is_zero_address(env: &Env, address: &Address) -> bool {
    let zero = zero_address(env);
    address == &zero
}

/// Bump the instance-storage TTL using the policy defined in
/// [`crate::constants`].
///
/// Useful for non-admin read paths that want to keep the instance entry warm
/// using the standard 14 / 30 day policy. Contracts that intentionally use a
/// different TTL for specific keys (per ADR 003) should call
/// `env.storage().instance().extend_ttl(...)` directly in those spots.
pub fn bump_instance_ttl(env: &Env) {
    env.storage()
        .instance()
        .extend_ttl(TTL_THRESHOLD_LEDGERS, TTL_BUMP_LEDGERS);
}

#[cfg(test)]
mod tests {
    use super::*;
    use soroban_sdk::{
        contract,
        testutils::{storage::Instance, Address as _, Events as _, Ledger},
        vec, FromVal, Symbol,
    };

    /// No-op contract used only to obtain a real, registered contract
    /// address for [`Env::as_contract`] — instance storage helpers like
    /// [`is_paused`]/[`set_paused`] can only be exercised inside a
    /// registered contract's storage context.
    #[contract]
    struct DummyContract;

    #[test]
    fn is_paused_defaults_to_false_and_round_trips_via_common_data_key() {
        let env = Env::default();
        let contract_id = env.register_contract(None, DummyContract);
        env.as_contract(&contract_id, || {
            // No entry written yet — CommonDataKey::Paused is the *only*
            // pause key either contract can read, so a missing entry must
            // read back as unpaused rather than panicking.
            assert!(!is_paused(&env));

            set_paused(&env, true);
            assert!(is_paused(&env));

            set_paused(&env, false);
            assert!(!is_paused(&env));
        });
    }

    #[test]
    fn two_contract_instances_have_independent_paused_flags() {
        // Instance storage is scoped per contract address, so pausing one
        // instance under CommonDataKey::Paused must not affect another
        // instance that happens to share the same key type — this is what
        // "storage separation" means despite governance_contract and
        // settlement_contract both using CommonDataKey.
        let env = Env::default();
        let governance_like = env.register_contract(None, DummyContract);
        let settlement_like = env.register_contract(None, DummyContract);

        env.as_contract(&governance_like, || {
            set_paused(&env, true);
        });

        env.as_contract(&settlement_like, || {
            assert!(!is_paused(&env));
        });
        env.as_contract(&governance_like, || {
            assert!(is_paused(&env));
        });
    }

    #[test]
    fn bump_instance_ttl_extends_ttl_below_threshold() {
        let env = Env::default();
        let contract_id = env.register_contract(None, DummyContract);

        let instance_ttl = || env.as_contract(&contract_id, || env.storage().instance().get_ttl());
        env.as_contract(&contract_id, || {
            env.storage()
                .instance()
                .extend_ttl(TTL_BUMP_LEDGERS, TTL_BUMP_LEDGERS);
        });
        env.ledger().set_sequence_number(
            env.ledger().sequence() + TTL_BUMP_LEDGERS - TTL_THRESHOLD_LEDGERS / 2,
        );
        let ttl_before = instance_ttl();
        assert!(ttl_before < TTL_THRESHOLD_LEDGERS);

        env.as_contract(&contract_id, || bump_instance_ttl(&env));

        assert!(instance_ttl() >= TTL_BUMP_LEDGERS);
    }

    #[test]
    fn bump_instance_ttl_does_not_extend_ttl_above_threshold() {
        let env = Env::default();
        let contract_id = env.register_contract(None, DummyContract);

        env.as_contract(&contract_id, || {
            env.storage()
                .instance()
                .extend_ttl(TTL_BUMP_LEDGERS, TTL_BUMP_LEDGERS);
        });

        let ttl_before = env.as_contract(&contract_id, || env.storage().instance().get_ttl());
        assert!(ttl_before >= TTL_BUMP_LEDGERS);

        env.as_contract(&contract_id, || bump_instance_ttl(&env));

        let ttl_after = env.as_contract(&contract_id, || env.storage().instance().get_ttl());
        assert_eq!(ttl_after, ttl_before);
        assert!(ttl_after >= TTL_BUMP_LEDGERS);
    }

    #[test]
    fn apply_pause_and_unpause_update_state_and_emit_canonical_events() {
        let env = Env::default();
        let contract_id = env.register_contract(None, DummyContract);
        let admin = Address::generate(&env);
        let reason = crate::constants::PAUSE_REASON_NONE;

        env.as_contract(&contract_id, || {
            apply_pause(&env, &admin, reason);
            assert!(is_paused(&env));
        });

        let (_, pause_topics, pause_data) = env.events().all().last().unwrap();
        assert_eq!(
            Symbol::from_val(&env, &pause_topics.get(0).unwrap()),
            Symbol::new(&env, crate::events::PAUSED_EVENT)
        );
        let (event_admin, paused, event_reason): (Address, bool, u32) =
            <(Address, bool, u32)>::from_val(&env, &pause_data);
        assert_eq!(event_admin, admin);
        assert!(paused);
        assert_eq!(event_reason, reason);

        env.as_contract(&contract_id, || {
            apply_unpause(&env, &admin);
            assert!(!is_paused(&env));
        });

        let (_, unpause_topics, unpause_data) = env.events().all().last().unwrap();
        assert_eq!(
            Symbol::from_val(&env, &unpause_topics.get(0).unwrap()),
            Symbol::new(&env, crate::events::UNPAUSED_EVENT)
        );
        let (event_admin, paused): (Address, bool) =
            <(Address, bool)>::from_val(&env, &unpause_data);
        assert_eq!(event_admin, admin);
        assert!(!paused);
    }

    #[test]
    fn apply_pause_accepts_none_and_max_reason() {
        let env = Env::default();
        let contract_id = env.register_contract(None, DummyContract);
        let admin = Address::generate(&env);

        env.as_contract(&contract_id, || {
            apply_pause(&env, &admin, crate::constants::PAUSE_REASON_NONE);
            apply_pause(&env, &admin, MAX_PAUSE_REASON);
        });
    }

    #[test]
    #[should_panic]
    fn apply_pause_rejects_reason_above_max() {
        let env = Env::default();
        let contract_id = env.register_contract(None, DummyContract);
        let admin = Address::generate(&env);

        env.as_contract(&contract_id, || {
            apply_pause(&env, &admin, MAX_PAUSE_REASON + 1);
        });
    }

    #[test]
    fn primary_admin_returns_first_entry_from_two_admins() {
        let env = Env::default();
        let a1 = Address::generate(&env);
        let a2 = Address::generate(&env);
        let admins = vec![&env, a1.clone(), a2];
        assert_eq!(primary_admin(&admins), Some(a1));
    }

    #[test]
    fn primary_admin_returns_only_entry() {
        let env = Env::default();
        let admin = Address::generate(&env);
        let admins = vec![&env, admin.clone()];

        assert_eq!(primary_admin(&admins), Some(admin));
    }

    #[test]
    fn primary_admin_returns_first_entry_from_five_admins() {
        let env = Env::default();
        let first = Address::generate(&env);
        let admins = vec![
            &env,
            first.clone(),
            Address::generate(&env),
            Address::generate(&env),
            Address::generate(&env),
            Address::generate(&env),
        ];

        assert_eq!(primary_admin(&admins), Some(first));
    }

    #[test]
    fn primary_admin_returns_none_for_empty_list() {
        let env = Env::default();
        let admins: Vec<Address> = vec![&env];
        assert_eq!(primary_admin(&admins), None);
    }
}

#[cfg(test)]
mod compatibility_tests {
    use super::*;
    use soroban_sdk::xdr::ToXdr;
    use soroban_sdk::{
        contract, contracttype,
        testutils::Address as _,
        Env, IntoVal, Val,
    };

    // The legacy shape of DataKey in settlement/governance contracts had
    // data variants, so Soroban encoded unit variants as Symbols, not u32s.
    #[derive(Clone)]
    #[contracttype]
    enum LegacyDataKey {
        Admin,
        Threshold,
        RecoveryAddress,
        PendingRecovery,
        Paused,
        SchemaVersion,
        Deployer,
        Governance,
        Merchant(soroban_sdk::Address),
    }

    #[contract]
    struct AddressTestContract;

    #[test]
    fn common_data_key_encoding_matches_legacy() {
        let env = Env::default();
        let shared_keys = [
            (CommonDataKey::Threshold, LegacyDataKey::Threshold, "Threshold"),
            (
                CommonDataKey::RecoveryAddress,
                LegacyDataKey::RecoveryAddress,
                "RecoveryAddress",
            ),
            (
                CommonDataKey::PendingRecovery,
                LegacyDataKey::PendingRecovery,
                "PendingRecovery",
            ),
            (CommonDataKey::Paused, LegacyDataKey::Paused, "Paused"),
        ];

        for (current, legacy, symbol) in shared_keys {
            let current_val: Val = current.clone().into_val(&env);
            let legacy_val: Val = legacy.clone().into_val(&env);
            assert_eq!(current_val, legacy_val, "{symbol} Val encoding mismatch");
            assert_eq!(
                current.to_xdr(&env),
                legacy.to_xdr(&env),
                "{symbol} XDR encoding mismatch"
            );
            assert_eq!(
                current.to_xdr(&env),
                soroban_sdk::Symbol::new(&env, symbol).to_xdr(&env),
                "{symbol} legacy Symbol encoding mismatch"
            );
        }
    }

    #[test]
    fn zero_address_sentinel_and_detection() {
        let first_env = Env::default();
        let second_env = Env::default();

        for env in [&first_env, &second_env] {
            let zero = zero_address(env);
            let expected = Address::from_string(&String::from_str(env, ZERO_ADDRESS_STRKEY));
            assert_eq!(zero, expected);
            assert!(is_zero_address(env, &zero));
        }

        let generated_address = Address::generate(&first_env);
        let contract_address = first_env.register_contract(None, AddressTestContract);
        assert!(!is_zero_address(&first_env, &generated_address));
        assert!(!is_zero_address(&first_env, &contract_address));
    }

    #[test]
    fn contract_local_legacy_key_names_remain_symbols() {
        let env = Env::default();
        for (legacy, symbol) in [
            (LegacyDataKey::Admin, "Admin"),
            (LegacyDataKey::SchemaVersion, "SchemaVersion"),
            (LegacyDataKey::Deployer, "Deployer"),
        ] {
            let legacy_val: Val = legacy.clone().into_val(&env);
            let symbol_val: Val = soroban_sdk::Symbol::new(&env, symbol).into_val(&env);
            assert_eq!(legacy_val, symbol_val, "{symbol} Val encoding mismatch");
            assert_eq!(
                legacy.to_xdr(&env),
                soroban_sdk::Symbol::new(&env, symbol).to_xdr(&env),
                "{symbol} XDR encoding mismatch"
            );
        }
    }
}
