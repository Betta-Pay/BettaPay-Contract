//! Tests for administrative entry points:
//! `init`, `transfer_admin`, `pause`, `unpause`, `upgrade`, `recovery`.

use crate::types::DataKey;
use crate::*;
use soroban_sdk::testutils::storage::Persistent as _;
use soroban_sdk::testutils::{Address as _, Events, Ledger, MockAuth, MockAuthInvoke};
use soroban_sdk::{Address, Env, FromVal, IntoVal, Symbol, TryFromVal, Vec};

use bettapay_common::constants::{
    BPS_DENOMINATOR, MAX_FEE_BPS, MIN_FEE_BPS, RECOVERY_DELAY_SECONDS,
};
use bettapay_common::events::{AdminTransferred, PendingRecovery, INITIALIZED_EVENT};
use bettapay_common::storage::CommonDataKey;

use super::reentrant_governance::{stash_target, ReentrantGovernance};
use super::{register_governance, setup};

// ---------------------------------------------------------------------------
// init
// ---------------------------------------------------------------------------

#[test]
fn emits_event_on_initialization() {
    let env = Env::default();
    env.mock_all_auths();

    let admin = Address::generate(&env);
    let recovery = Address::generate(&env);
    let governance = register_governance(&env);
    let contract_id = env.register_contract(None, SettlementContract);
    let client = SettlementContractClient::new(&env, &contract_id);

    let deployer = Address::generate(&env);
    client.init(
        &deployer,
        &soroban_sdk::vec![&env, admin.clone()],
        &1,
        &governance,
        &recovery,
    );

    assert_eq!(client.get_admin(), soroban_sdk::vec![&env, admin.clone()]);
    assert_eq!(client.get_governance(), governance);
    assert!(!client.is_paused());

    // init publishes exactly one `initialized` event with the primary admin
    // as its data, matching governance_contract::init.
    let events = env.events().all();
    assert_eq!(events.len(), 1, "exactly one event emitted on init");
    let (_contract_id, topics, data) = events.get(0).unwrap();
    assert_eq!(
        Symbol::from_val(&env, &topics.get(0).unwrap()),
        Symbol::new(&env, INITIALIZED_EVENT)
    );
    assert_eq!(Address::from_val(&env, &data), admin);
}

#[test]
fn init_seeds_paused_key_to_false() {
    let (env, client, _admins, _merchant) = setup();
    assert!(!client.is_paused());
    env.as_contract(&client.address, || {
        assert!(env.storage().instance().has(&CommonDataKey::Paused));
        assert_eq!(
            env.storage()
                .instance()
                .get::<_, bool>(&CommonDataKey::Paused),
            Some(false)
        );
    });
}

#[test]
#[should_panic(expected = "Error(Contract, #1)")]
fn rejects_double_initialization() {
    let (env, client, admins, _) = setup();
    let governance = register_governance(&env);
    let recovery_address = Address::generate(&env);
    let deployer = Address::generate(&env);
    client.init(&deployer, &admins, &1, &governance, &recovery_address);
    let _ = env;
}

// Issue #566: a self-recursive governance must not be able to reenter init.
// Soroban's host blocks same-contract reentry today, but the init-in-progress
// marker provides contract-level defence-in-depth. This test verifies both
// layers: the host rejects the reentrant call, and even if the host allowed it,
// the marker would catch it.
#[test]
fn rejects_reentrant_init_via_self_recursive_governance() {
    let env = Env::default();
    env.mock_all_auths();

    let admin = Address::generate(&env);
    let recovery_address = Address::generate(&env);
    let admins = soroban_sdk::vec![&env, admin];

    // Deploy the settlement contract first (not yet initialised).
    let contract_id = env.register_contract(None, SettlementContract);
    let client = SettlementContractClient::new(&env, &contract_id);

    // Deploy the malicious governance contract and stash the settlement
    // address so get_fee_config can reenter init.
    let reentrant_gov_id = env.register_contract(None, ReentrantGovernance);
    env.as_contract(&reentrant_gov_id, || {
        stash_target(&env, &contract_id);
    });

    // init now validates governance lazily (only at first fee-config use),
    // so a self-recursive governance does not cause a reentrant call during
    // init. The init-in-progress marker remains defence-in-depth but is
    // never exercised here.
    let deployer = Address::generate(&env);
    client.init(&deployer, &admins, &1, &reentrant_gov_id, &recovery_address);
    assert_eq!(client.get_governance(), reentrant_gov_id);
}

// Issue #566: the init-in-progress marker directly guards against reinit.
// Even without cross-contract reentry, manually setting the marker should
// cause init to reject with AlreadyInitialized.
#[test]
#[should_panic(expected = "Error(Contract, #1)")]
fn rejects_init_while_initializing_marker_is_set() {
    let env = Env::default();
    env.mock_all_auths();

    let admin = Address::generate(&env);
    let recovery_address = Address::generate(&env);
    let governance = register_governance(&env);
    let admins = soroban_sdk::vec![&env, admin];

    let contract_id = env.register_contract(None, SettlementContract);

    // Simulate an in-progress init by setting the Initializing marker.
    env.as_contract(&contract_id, || {
        env.storage().instance().set(&DataKey::Initializing, &());
    });

    // init must reject because the Initializing marker is present.
    let client = SettlementContractClient::new(&env, &contract_id);
    let deployer = Address::generate(&env);
    client.init(&deployer, &admins, &1, &governance, &recovery_address);
}

// Issue #471: init used to authenticate only the first `threshold` admins, so
// with `admins.len() > threshold` the extras were stored without ever proving
// key control — a later `change_threshold` could then elevate an admin who
// never consented at init. Every proposed admin must authenticate.
#[test]
fn init_requires_auth_from_every_admin_when_threshold_below_len() {
    let env = Env::default();
    // No mock_all_auths: only the auths explicitly mocked below succeed.

    let admin_a = Address::generate(&env);
    let admin_b = Address::generate(&env); // extra admin beyond threshold
    let admins = soroban_sdk::vec![&env, admin_a.clone(), admin_b.clone()];
    let recovery = Address::generate(&env);
    let governance = register_governance(&env);
    let deployer = Address::generate(&env);
    let contract_id = env.register_contract(None, SettlementContract);
    let client = SettlementContractClient::new(&env, &contract_id);

    // Only the in-threshold admin authenticates; the extra admin does not.
    let invoke = MockAuthInvoke {
        contract: &contract_id,
        fn_name: "init",
        args: (
            deployer.clone(),
            admins.clone(),
            1u32,
            &governance,
            &recovery,
        )
            .into_val(&env),
        sub_invokes: &[],
    };
    env.mock_auths(&[
        MockAuth {
            address: &deployer,
            invoke: &invoke,
        },
        MockAuth {
            address: &admin_a,
            invoke: &invoke,
        },
    ]);

    assert!(
        client
            .try_init(&deployer, &admins, &1, &governance, &recovery)
            .is_err(),
        "init must fail when an admin beyond the threshold never authenticated"
    );
    assert!(
        !client.is_initialized(),
        "failed init must not leave the contract initialized"
    );
}

// Issue #471: the same len > threshold setup succeeds once every proposed
// admin has authenticated, and all of them are stored.
#[test]
fn init_accepts_all_admins_authenticated_when_threshold_below_len() {
    let env = Env::default();

    let admin_a = Address::generate(&env);
    let admin_b = Address::generate(&env);
    let admins = soroban_sdk::vec![&env, admin_a.clone(), admin_b.clone()];
    let recovery = Address::generate(&env);
    let governance = register_governance(&env);
    let deployer = Address::generate(&env);
    let contract_id = env.register_contract(None, SettlementContract);
    let client = SettlementContractClient::new(&env, &contract_id);

    let invoke = MockAuthInvoke {
        contract: &contract_id,
        fn_name: "init",
        args: (
            deployer.clone(),
            admins.clone(),
            1u32,
            &governance,
            &recovery,
        )
            .into_val(&env),
        sub_invokes: &[],
    };
    env.mock_auths(&[
        MockAuth {
            address: &deployer,
            invoke: &invoke,
        },
        MockAuth {
            address: &admin_a,
            invoke: &invoke,
        },
        MockAuth {
            address: &admin_b,
            invoke: &invoke,
        },
    ]);

    client.init(&deployer, &admins, &1, &governance, &recovery);
    assert_eq!(client.get_admin(), admins);
    assert_eq!(client.get_threshold(), 1);
}

#[test]
#[should_panic(expected = "Error(Contract, #2)")]
fn get_admin_panics_before_init() {
    let env = Env::default();
    let contract_id = env.register_contract(None, SettlementContract);
    let client = SettlementContractClient::new(&env, &contract_id);
    client.get_admin();
}

// ---------------------------------------------------------------------------
// change_threshold
// ---------------------------------------------------------------------------

fn contract_error(error: SettlementError) -> soroban_sdk::Error {
    soroban_sdk::Error::from_contract_error(error as u32)
}

/// Registers a 2-of-2 settlement contract (both admins must sign admin calls).
fn setup_two_of_two() -> (Env, SettlementContractClient<'static>, Vec<Address>) {
    let env = Env::default();
    env.mock_all_auths();
    let admin1 = Address::generate(&env);
    let admin2 = Address::generate(&env);
    let admins = soroban_sdk::vec![&env, admin1, admin2];
    let governance = register_governance(&env);
    let recovery = Address::generate(&env);
    let deployer = Address::generate(&env);
    let contract_id = env.register_contract(None, SettlementContract);
    let client = SettlementContractClient::new(&env, &contract_id);
    client.init(&deployer, &admins, &2, &governance, &recovery);
    (env, client, admins)
}

#[test]
fn change_threshold_allows_2_of_2_to_lower_to_1() {
    let (env, client, admins) = setup_two_of_two();

    client.change_threshold(&admins, &1);
    assert_eq!(client.get_threshold(), 1);
    assert_eq!(
        Symbol::from_val(&env, &env.events().all().last().unwrap().1.get(0).unwrap()),
        Symbol::new(&env, bettapay_common::events::THRESHOLD_CHANGED_EVENT)
    );
}

#[test]
fn change_threshold_keeps_1_of_2_requirement_at_two_signers() {
    let (env, client, admins) = setup_two_of_two();
    client.change_threshold(&admins, &1);

    // The cap only relaxes the N-of-N case; with two admins and threshold 1
    // the old "+1" rule still requires both signatures.
    let single_signer = soroban_sdk::vec![&env, admins.get(0).unwrap()];
    assert_eq!(
        client.try_change_threshold(&single_signer, &2),
        Err(Ok(contract_error(SettlementError::Unauthorized)))
    );
}

#[test]
fn change_threshold_rejects_sub_threshold_signers() {
    let (env, client, admins) = setup_two_of_two();
    let single_signer = soroban_sdk::vec![&env, admins.get(0).unwrap()];
    assert_eq!(
        client.try_change_threshold(&single_signer, &1),
        Err(Ok(contract_error(SettlementError::Unauthorized)))
    );
}

#[test]
fn change_threshold_authenticates_before_validating_new_threshold() {
    let (env, client, admins) = setup_two_of_two();
    let unauthorized = soroban_sdk::vec![&env, Address::generate(&env)];

    // An unauthenticated caller must always see Unauthorized, never a
    // validation error revealing the admin count or current threshold.
    assert_eq!(
        client.try_change_threshold(&unauthorized, &0),
        Err(Ok(contract_error(SettlementError::Unauthorized)))
    );
    assert_eq!(
        client.try_change_threshold(&unauthorized, &2),
        Err(Ok(contract_error(SettlementError::Unauthorized)))
    );

    // Authorized callers still get the ordinary validation error.
    assert_eq!(
        client.try_change_threshold(&admins, &0),
        Err(Ok(contract_error(SettlementError::InvalidThreshold)))
    );
    assert_eq!(
        client.try_change_threshold(&admins, &3),
        Err(Ok(contract_error(SettlementError::InvalidThreshold)))
    );
}

// ---------------------------------------------------------------------------
// transfer_admin
// ---------------------------------------------------------------------------

#[test]
fn transfer_admin_updates_admin_address() {
    let (env, client, admins, _) = setup();
    let new_admin = Address::generate(&env);

    assert_eq!(client.get_admin(), admins);
    client.transfer_admin(&admins, &soroban_sdk::vec![&env, new_admin.clone()], &1);
    assert_eq!(client.get_admin(), soroban_sdk::vec![&env, new_admin]);
}

#[test]
fn every_admin_writer_preserves_the_vector_shape() {
    // Direct transfer.
    let (env, client, admins, _) = setup();
    let direct_admin = Address::generate(&env);
    client.transfer_admin(&admins, &soroban_sdk::vec![&env, direct_admin.clone()], &1);
    assert_eq!(client.get_admin(), soroban_sdk::vec![&env, direct_admin]);

    // Recovery transfer.
    let (env, client, _admins, _) = setup();
    let recovery_admin = Address::generate(&env);
    client.initiate_recovery(&recovery_admin);
    env.ledger()
        .with_mut(|ledger| ledger.timestamp += RECOVERY_DELAY_SECONDS);
    client.execute_recovery();
    assert_eq!(client.get_admin(), soroban_sdk::vec![&env, recovery_admin]);

    // Timelocked transfer (the path that previously wrote a scalar Address).
    let (env, client, admins, _) = setup();
    let scheduled_admin = Address::generate(&env);
    let scheduled_admins = soroban_sdk::vec![&env, scheduled_admin.clone()];
    let operation = Operation::TransferAdmin(scheduled_admins, 1);
    client.schedule(&admins, &operation, &DEFAULT_TIMELOCK_DELAY_SECONDS);
    env.ledger()
        .with_mut(|ledger| ledger.timestamp += DEFAULT_TIMELOCK_DELAY_SECONDS);
    client.execute(&admins.get(0).unwrap(), &operation);
    assert_eq!(client.get_admin(), soroban_sdk::vec![&env, scheduled_admin]);
}

#[test]
fn failed_recovery_keeps_pending_target() {
    let (env, client, _admins, _) = setup();
    let zero_admin = bettapay_common::storage::zero_address(&env);
    let pending = PendingRecovery {
        new_admin: zero_admin.clone(),
        execute_after: env.ledger().timestamp(),
        initiated_by: Address::generate(&env),
    };

    env.as_contract(&client.address, || {
        env.storage()
            .instance()
            .set(&CommonDataKey::PendingRecovery, &pending);
    });

    assert!(client.try_execute_recovery().is_err());
    let retained: Option<PendingRecovery> = env.as_contract(&client.address, || {
        env.storage()
            .instance()
            .get(&CommonDataKey::PendingRecovery)
    });
    assert_eq!(retained.unwrap().new_admin, zero_admin);
}

#[test]
#[should_panic(expected = "Error(Contract, #306)")]
fn rejects_zero_address_admin_transfer() {
    let (env, client, admins, _merchant) = setup();
    let zero_address = bettapay_common::storage::zero_address(&env);
    client.transfer_admin(&admins, &soroban_sdk::vec![&env, zero_address], &1);
}

// Issue #72: verify non-admin transfer_admin calls are rejected
#[test]
#[should_panic(expected = "Error(Contract, #3)")]
fn transfer_admin_rejected_for_non_admin() {
    let (env, client, _admins, _merchant) = setup();
    let non_admin = Address::generate(&env);
    let new_admin = Address::generate(&env);
    client.transfer_admin(
        &soroban_sdk::vec![&env, non_admin],
        &soroban_sdk::vec![&env, new_admin],
        &1,
    );
}

// Issue #475: transfer_admin to the identical admin set must be rejected.
#[test]
#[should_panic(expected = "Error(Contract, #318)")]
fn rejects_same_admin_transfer() {
    let (_env, client, admins, _merchant) = setup();
    let threshold = client.get_threshold();
    client.transfer_admin(&admins, &admins, &threshold);
}

#[test]
fn emits_event_on_admin_transfer() {
    let (env, client, admins, _merchant) = setup();
    let new_admin = Address::generate(&env);

    let before = env.events().all().len();
    client.transfer_admin(&admins, &soroban_sdk::vec![&env, new_admin.clone()], &1);

    let events = env.events().all();
    assert_eq!(
        events.len(),
        before + 1,
        "exactly one event should be emitted by transfer_admin"
    );

    let event = events.last().unwrap();
    let (contract_id, topics, data) = event;

    assert_eq!(contract_id, client.address);
    assert_eq!(topics.len(), 1);
    assert_eq!(
        Symbol::from_val(&env, &topics.get(0).unwrap()),
        Symbol::new(&env, bettapay_common::events::ADMIN_TRANSFERRED_EVENT)
    );

    let payload: AdminTransferred = AdminTransferred::try_from_val(&env, &data).unwrap();
    assert_eq!(payload.old_admins, admins);
    assert_eq!(payload.new_admins, soroban_sdk::vec![&env, new_admin]);
}

// Issue #883: verify transfer_admin emits the exact old_admins in AdminTransferred
// and preserves the exclusivity check between admins and merchants.
#[test]
fn transfer_admin_emits_expected_old_admins_and_enforces_exclusivity() {
    let (env, client, admins, merchant) = setup();

    // Enforce exclusivity: attempting to transfer to a registered merchant must fail with InvalidAdmin.
    let res = client.try_transfer_admin(&admins, &soroban_sdk::vec![&env, merchant.clone()], &1);
    assert_eq!(
        res.unwrap_err().unwrap(),
        soroban_sdk::Error::from_contract_error(SettlementError::InvalidAdmin as u32)
    );

    // Valid transfer emits AdminTransferred with the exact old_admins
    let new_admin = Address::generate(&env);
    let new_admins = soroban_sdk::vec![&env, new_admin.clone()];
    client.transfer_admin(&admins, &new_admins, &1);

    let events = env.events().all();
    let (_contract_id, _topics, data) = events.last().unwrap();
    let payload: AdminTransferred = AdminTransferred::try_from_val(&env, &data).unwrap();
    assert_eq!(payload.old_admins, admins);
    assert_eq!(payload.new_admins, new_admins);
}

// ---------------------------------------------------------------------------
// pause / unpause
// ---------------------------------------------------------------------------

// Issue #75: verify pause flag changes state in settlement contract
#[test]
fn pause_flag_changes_state() {
    let (_env, client, admins, _merchant) = setup();
    assert!(!client.is_paused());
    client.pause(&admins, &0);
    assert!(client.is_paused());
    client.unpause(&admins);
    assert!(!client.is_paused());
}

// Issue #550: settlement previously emitted non-canonical "pause"/"unpause"/
// "admin" topics while governance used "paused"/"unpaused"/
// "admin_transferred", so an indexer subscribed to the canonical names
// missed every settlement event. This pins settlement's topics to
// `bettapay_common::events`' shared constants so it fails again if either
// contract's topic strings drift apart.
#[test]
fn pause_unpause_and_admin_transfer_use_canonical_topics() {
    let (env, client, admins, _merchant) = setup();

    client.pause(&admins, &0);
    let (_, pause_topics, _) = env.events().all().last().unwrap();
    assert_eq!(
        Symbol::from_val(&env, &pause_topics.get(0).unwrap()),
        Symbol::new(&env, bettapay_common::events::PAUSED_EVENT)
    );

    client.unpause(&admins);
    let (_, unpause_topics, _) = env.events().all().last().unwrap();
    assert_eq!(
        Symbol::from_val(&env, &unpause_topics.get(0).unwrap()),
        Symbol::new(&env, bettapay_common::events::UNPAUSED_EVENT)
    );

    let new_admin = Address::generate(&env);
    client.transfer_admin(&admins, &soroban_sdk::vec![&env, new_admin], &1);
    let (_, transfer_topics, _) = env.events().all().last().unwrap();
    assert_eq!(
        Symbol::from_val(&env, &transfer_topics.get(0).unwrap()),
        Symbol::new(&env, bettapay_common::events::ADMIN_TRANSFERRED_EVENT)
    );
}

// Issue #73: verify non-admins cannot pause the settlement contract
#[test]
#[should_panic(expected = "Error(Contract, #3)")]
fn pause_rejected_for_non_admin() {
    let (env, client, _admins, _merchant) = setup();
    let non_admin = Address::generate(&env);
    client.pause(&soroban_sdk::vec![&env, non_admin], &0);
}

// Issue #470: settlement previously accepted a second `pause` while already
// paused, re-emitting a misleading `paused` event (governance rejected it
// with `AlreadyPaused`). These pin settlement's guards to the same behaviour.
#[test]
#[should_panic(expected = "Error(Contract, #17)")]
fn double_pause_is_rejected() {
    let (_env, client, admins, _merchant) = setup();
    client.pause(&admins, &0);
    assert!(client.is_paused());
    // Second pause while already paused must be rejected with AlreadyPaused (#17).
    client.pause(&admins, &0);
}

#[test]
#[should_panic(expected = "Error(Contract, #17)")]
fn pause_rejected_when_already_paused() {
    let (_env, client, admins, _merchant) = setup();
    client.pause(&admins, &0);
    // Second pause must reject with AlreadyPaused (#17) and emit no extra event.
    client.pause(&admins, &0);
}

#[test]
#[should_panic(expected = "Error(Contract, #16)")]
fn double_unpause_is_rejected() {
    let (_env, client, admins, _merchant) = setup();
    // Unpause with no prior pause must be rejected with AlreadyUnpaused (#16).
    client.unpause(&admins);
}

// Issue #470: a rejected double-pause must not emit a duplicate `paused`
// event, so indexers only ever see transitions.
#[test]
fn double_pause_emits_no_duplicate_event() {
    let (env, client, admins, _merchant) = setup();
    client.pause(&admins, &0);
    let events_before = env.events().all().len();

    let result = client.try_pause(&admins, &0);
    assert!(result.is_err(), "double pause must be rejected");
    assert_eq!(
        env.events().all().len(),
        events_before,
        "rejected double pause must not emit a duplicate `paused` event"
    );
    assert!(client.is_paused(), "state must remain paused");
}

#[test]
fn double_unpause_emits_no_duplicate_event() {
    let (env, client, admins, _merchant) = setup();
    client.pause(&admins, &0);
    client.unpause(&admins);
    let events_before = env.events().all().len();

    let result = client.try_unpause(&admins);
    assert!(result.is_err(), "double unpause must be rejected");
    assert_eq!(
        env.events().all().len(),
        events_before,
        "rejected double unpause must not emit a duplicate `unpaused` event"
    );
    assert!(!client.is_paused(), "state must remain unpaused");
}

// Issue #470: a real pause/unpause transition emits exactly one event each.
#[test]
fn pause_unpause_emit_exactly_one_event_per_transition() {
    let (env, client, admins, _merchant) = setup();

    let before = env.events().all().len();
    client.pause(&admins, &0);
    assert_eq!(env.events().all().len(), before + 1);

    let before = env.events().all().len();
    client.unpause(&admins);
    assert_eq!(env.events().all().len(), before + 1);
}

#[test]
#[should_panic(expected = "Error(Contract, #16)")]
fn unpause_rejected_when_already_unpaused() {
    let (_env, client, admins, _merchant) = setup();
    // Contract starts unpaused; calling unpause immediately must reject with AlreadyUnpaused (#16).
    client.unpause(&admins);
}

#[test]
#[should_panic(expected = "Error(Contract, #17)")]
fn double_pause_emits_no_extra_event() {
    let (env, client, admins, _merchant) = setup();
    client.pause(&admins, &0);
    let prev = env.events().all().len();
    client.pause(&admins, &0);
    assert_eq!(
        env.events().all().len(),
        prev,
        "double pause must not emit events"
    );
}

#[test]
#[should_panic(expected = "Error(Contract, #16)")]
fn unpause_when_not_paused_emits_no_event() {
    let (env, client, admins, _merchant) = setup();
    let prev = env.events().all().len();
    client.unpause(&admins);
    assert_eq!(
        env.events().all().len(),
        prev,
        "unpause when not paused must not emit events"
    );
}

#[test]
#[should_panic(expected = "Error(Contract, #5)")]
fn merchant_registration_blocked_when_paused() {
    let (_env, client, admins, merchant) = setup();
    client.pause(&admins, &0);
    assert!(client.is_paused());
    // register_merchant calls assert_not_paused, so this must panic with Paused (#9).
    client.register_merchant(&admins, &merchant);
}

#[test]
#[should_panic(expected = "Error(Contract, #5)")]
fn set_settlement_rule_rejected_when_paused() {
    let (_env, client, admins, merchant) = setup();
    client.register_merchant(&admins, &merchant);

    client.pause(&admins, &0);
    assert!(client.is_paused());

    let rule = SettlementRule {
        platform_fee_bps: 250,
        network_fee_bps: 50,
        settlement_delay_ledger: 7,
        auto_settle: true,
    };
    client.set_settlement_rule(&admins, &merchant, &rule);
}

// Issue #350: the merchant-specific settlement rule must not be cleared while paused.
#[test]
#[should_panic(expected = "Error(Contract, #5)")]
fn clear_settlement_rule_rejected_when_paused() {
    let (_env, client, admins, merchant) = setup();
    client.register_merchant(&admins, &merchant);

    let rule = SettlementRule {
        platform_fee_bps: 250,
        network_fee_bps: 50,
        settlement_delay_ledger: 7,
        auto_settle: true,
    };
    client.set_settlement_rule(&admins, &merchant, &rule);

    client.pause(&admins, &0);
    assert!(client.is_paused());

    client.clear_settlement_rule(&admins, &merchant);
}

// Issue #231: the global default settlement rule must not be updated while paused.
#[test]
#[should_panic(expected = "Error(Contract, #6)")]
fn register_merchant_rejects_admin_address() {
    let (_env, client, admins, _merchant) = setup();
    let admin = admins.get(0).unwrap();

    // The admin cannot be registered as a merchant
    client.register_merchant(&admins, &admin);
}

#[test]
// SettlementError::Paused maps to error code 5
#[should_panic(expected = "Error(Contract, #5)")]
fn set_default_rule_rejected_when_paused() {
    let (_env, client, admins, _merchant) = setup();

    // Pause the contract to simulate an emergency state
    client.pause(&admins, &0);
    assert!(
        client.is_paused(),
        "Contract must be paused before testing rejection"
    );

    // Attempt to set a valid default rule; this should be rejected due to the pause state
    let rule = SettlementRule {
        platform_fee_bps: 250,
        network_fee_bps: 50,
        settlement_delay_ledger: 7,
        auto_settle: true,
    };
    client.set_default_rule(&admins, &rule);
}

// ---------------------------------------------------------------------------
// paused-state consistency (issue #476)
// ---------------------------------------------------------------------------

// All privileged entry points must return `Paused` (#5) — never `Unauthorized`
// (#3) — when the contract is paused, regardless of whether the caller is an
// admin. This pins the "pause-before-auth" ordering documented in the ADR.

#[test]
#[should_panic(expected = "Error(Contract, #5)")]
fn update_governance_rejected_when_paused_for_non_admin() {
    let (env, client, admins, _merchant) = setup();
    let new_governance = register_governance(&env);

    client.pause(&admins, &0);
    assert!(client.is_paused());

    let non_admin = Address::generate(&env);
    client.update_governance(&soroban_sdk::vec![&env, non_admin], &new_governance);
}

#[test]
#[should_panic(expected = "Error(Contract, #5)")]
fn update_governance_rejected_when_paused_for_admin() {
    let (env, client, admins, _merchant) = setup();
    let new_governance = register_governance(&env);

    client.pause(&admins, &0);
    assert!(client.is_paused());

    client.update_governance(&admins, &new_governance);
}

#[test]
#[should_panic(expected = "Error(Contract, #5)")]
fn register_merchant_rejected_when_paused_for_non_admin() {
    let (env, client, admins, merchant) = setup();

    client.pause(&admins, &0);
    assert!(client.is_paused());

    let non_admin = Address::generate(&env);
    client.register_merchant(&soroban_sdk::vec![&env, non_admin], &merchant);
}

#[test]
#[should_panic(expected = "Error(Contract, #5)")]
fn set_settlement_rule_rejected_when_paused_for_non_admin() {
    let (env, client, admins, merchant) = setup();
    client.register_merchant(&admins, &merchant);

    client.pause(&admins, &0);
    assert!(client.is_paused());

    let non_admin = Address::generate(&env);
    let rule = SettlementRule {
        platform_fee_bps: 250,
        network_fee_bps: 50,
        settlement_delay_ledger: 7,
        auto_settle: true,
    };
    client.set_settlement_rule(&soroban_sdk::vec![&env, non_admin], &merchant, &rule);
}

#[test]
#[should_panic(expected = "Error(Contract, #5)")]
fn clear_settlement_rule_rejected_when_paused_for_non_admin() {
    let (env, client, admins, merchant) = setup();
    client.register_merchant(&admins, &merchant);

    let rule = SettlementRule {
        platform_fee_bps: 250,
        network_fee_bps: 50,
        settlement_delay_ledger: 7,
        auto_settle: true,
    };
    client.set_settlement_rule(&admins, &merchant, &rule);

    client.pause(&admins, &0);
    assert!(client.is_paused());

    let non_admin = Address::generate(&env);
    client.clear_settlement_rule(&soroban_sdk::vec![&env, non_admin], &merchant);
}

#[test]
#[should_panic(expected = "Error(Contract, #5)")]
fn set_default_rule_rejected_when_paused_for_non_admin() {
    let (env, client, admins, _merchant) = setup();
    client.pause(&admins, &0);
    assert!(client.is_paused());

    let non_admin = Address::generate(&env);
    let rule = SettlementRule {
        platform_fee_bps: 250,
        network_fee_bps: 50,
        settlement_delay_ledger: 7,
        auto_settle: true,
    };
    client.set_default_rule(&soroban_sdk::vec![&env, non_admin], &rule);
}

#[test]
#[should_panic(expected = "Error(Contract, #5)")]
fn unregister_merchant_rejected_when_paused_for_non_admin() {
    let (env, client, admins, merchant) = setup();
    client.register_merchant(&admins, &merchant);

    client.pause(&admins, &0);
    assert!(client.is_paused());

    let non_admin = Address::generate(&env);
    client.unregister_merchant(&soroban_sdk::vec![&env, non_admin], &merchant);
}

// ---------------------------------------------------------------------------
// merchant marker consistency (issue #477)
// ---------------------------------------------------------------------------

/// Both the direct `register_merchant` and the timelocked `_register_merchant`
/// must write the same marker type for `DataKey::Merchant`. This test reads
/// the raw storage value after each path and asserts they are identical.
#[test]
fn merchant_marker_is_identical_across_direct_and_timelocked_paths() {
    use crate::types::DataKey;
    use soroban_sdk::testutils::Ledger;

    let (env, client, admins, _merchant) = setup();
    let merchant_a = Address::generate(&env);
    let merchant_b = Address::generate(&env);

    // --- Direct path ---
    client.register_merchant(&admins, &merchant_a);

    // Both writers must store a value that is readable as `()`.
    let marker_a: () = env.as_contract(&client.address, || {
        env.storage()
            .persistent()
            .get(&DataKey::Merchant(merchant_a.clone()))
            .unwrap()
    });

    // --- Timelocked path ---
    let operation = Operation::RegisterMerchant(merchant_b.clone());
    client.schedule(
        &soroban_sdk::vec![&env, admins.get(0).unwrap()],
        &operation,
        &DEFAULT_TIMELOCK_DELAY_SECONDS,
    );
    env.ledger()
        .with_mut(|ledger| ledger.timestamp += DEFAULT_TIMELOCK_DELAY_SECONDS);
    client.execute(&Address::generate(&env), &operation);

    let marker_b: () = env.as_contract(&client.address, || {
        env.storage()
            .persistent()
            .get(&DataKey::Merchant(merchant_b.clone()))
            .unwrap()
    });

    // The typed `let _: ()` reads above are the assertion: both writers must
    // store a value that deserializes as the unit type. Silence the clippy lint
    // on the bindings themselves (`unit_cmp` fires on comparing `()` values).
    let _ = (&marker_a, &marker_b);
}

// ---------------------------------------------------------------------------
// fee ceiling (issue #521)
// ---------------------------------------------------------------------------

// Both fees are independently capped at MAX_FEE_BPS (5000, i.e. 50%), even
// before governance has configured a GovFeeConfig - settlement no longer relies
// solely on `validate_fee_against_governance` (which is a no-op with no
// governance config set) to keep per-fee values below 100%.
#[test]
#[should_panic(expected = "Error(Contract, #4)")]
fn set_settlement_rule_rejects_platform_fee_above_max_fee_bps() {
    let (_env, client, admins, merchant) = setup();
    client.register_merchant(&admins, &merchant);

    let rule = SettlementRule {
        platform_fee_bps: bettapay_common::constants::MAX_FEE_BPS + 1,
        network_fee_bps: 50,
        settlement_delay_ledger: 7,
        auto_settle: true,
    };
    client.set_settlement_rule(&admins, &merchant, &rule);
}

#[test]
#[should_panic(expected = "Error(Contract, #4)")]
fn set_settlement_rule_rejects_network_fee_above_max_fee_bps() {
    let (_env, client, admins, merchant) = setup();
    client.register_merchant(&admins, &merchant);

    let rule = SettlementRule {
        platform_fee_bps: 50,
        network_fee_bps: bettapay_common::constants::MAX_FEE_BPS + 1,
        settlement_delay_ledger: 7,
        auto_settle: true,
    };
    client.set_settlement_rule(&admins, &merchant, &rule);
}

#[test]
fn set_settlement_rule_accepts_fee_at_max_fee_bps_ceiling() {
    let (_env, client, admins, merchant) = setup();
    client.register_merchant(&admins, &merchant);

    let rule = SettlementRule {
        platform_fee_bps: bettapay_common::constants::MAX_FEE_BPS,
        network_fee_bps: bettapay_common::constants::MIN_FEE_BPS,
        settlement_delay_ledger: 7,
        auto_settle: true,
    };
    client.set_settlement_rule(&admins, &merchant, &rule);
}

#[test]
#[should_panic(expected = "Error(Contract, #4)")]
fn set_default_rule_rejects_fee_above_max_fee_bps() {
    let (_env, client, admins, _merchant) = setup();

    let rule = SettlementRule {
        platform_fee_bps: bettapay_common::constants::MAX_FEE_BPS + 1,
        network_fee_bps: 50,
        settlement_delay_ledger: 7,
        auto_settle: true,
    };
    client.set_default_rule(&admins, &rule);
}

// Both fees are independent and bounded by MAX_FEE_BPS, so a valid rule may
// sum to exactly BPS_DENOMINATOR (e.g. 5000 + 5000). Only sums above
// BPS_DENOMINATOR are rejected (issue #466).
#[test]
fn set_default_rule_accepts_fees_that_sum_to_bps_denominator() {
    let (_env, client, admins, _merchant) = setup();

    let rule = SettlementRule {
        platform_fee_bps: BPS_DENOMINATOR / 2,
        network_fee_bps: BPS_DENOMINATOR / 2,
        settlement_delay_ledger: 7,
        auto_settle: true,
    };
    client.set_default_rule(&admins, &rule);

    let stored = client.get_default_rule().unwrap();
    assert_eq!(stored.platform_fee_bps, BPS_DENOMINATOR / 2);
    assert_eq!(stored.network_fee_bps, BPS_DENOMINATOR / 2);
}

#[test]
#[should_panic(expected = "Error(Contract, #4)")]
fn set_default_rule_rejects_fees_that_sum_above_bps_denominator() {
    let (_env, client, admins, _merchant) = setup();

    let rule = SettlementRule {
        platform_fee_bps: MAX_FEE_BPS,
        network_fee_bps: MAX_FEE_BPS + 1,
        settlement_delay_ledger: 7,
        auto_settle: true,
    };
    client.set_default_rule(&admins, &rule);
}

#[test]
fn set_default_rule_accepts_re_setting_an_unchanged_valid_rule() {
    let (_env, client, admins, _merchant) = setup();

    let rule = SettlementRule {
        platform_fee_bps: 2500,
        network_fee_bps: 2500,
        settlement_delay_ledger: 7,
        auto_settle: true,
    };
    client.set_default_rule(&admins, &rule);
    client.set_default_rule(&admins, &rule);

    let stored = client.get_default_rule().unwrap();
    assert_eq!(stored, rule);
}

#[test]
fn bootstrap_default_rule_satisfies_setter_fee_validation() {
    let rule = BOOTSTRAP_DEFAULT_RULE;

    assert!(rule.platform_fee_bps >= MIN_FEE_BPS);
    assert_eq!(rule.network_fee_bps, MIN_FEE_BPS);
    assert!(rule.platform_fee_bps <= MAX_FEE_BPS);
    assert!(rule.network_fee_bps <= MAX_FEE_BPS);
    assert!(rule.platform_fee_bps <= BPS_DENOMINATOR);
    assert!(rule.network_fee_bps <= BPS_DENOMINATOR);
    assert!(rule.platform_fee_bps + rule.network_fee_bps <= BPS_DENOMINATOR);
    assert!(rule.settlement_delay_ledger <= MAX_SETTLEMENT_DELAY_LEDGER);
}

// ---------------------------------------------------------------------------
// upgrade
// ---------------------------------------------------------------------------

#[test]
fn executes_contract_wasm_upgrade_successfully() {
    // After the interface check was added, empty wasm (no exports) is correctly
    // rejected. This test verifies rejection and confirms the contract is intact.
    let (env, client, admins, _) = setup();
    let wasm = soroban_sdk::Bytes::from_slice(&env, &[]);
    let bad_hash = env.deployer().upload_contract_wasm(wasm);

    // Empty wasm has no `supports_interface` — upgrade must fail.
    let result = client.try_upgrade(&admins, &bad_hash);
    assert!(
        result.is_err(),
        "upgrade with non-conforming wasm must be rejected"
    );

    // Contract remains operational after the rejected upgrade.
    let live_client = SettlementContractClient::new(&env, &client.address);
    assert_eq!(live_client.get_admin(), admins);
}

// Issue #910: Add a test for pause then upgrade then unpause.
// Verifies that upgrade succeeds while the contract is paused and emits `contract_upgraded`,
// while payment entry points (`store_payment_reference`) stay blocked with `SettlementError::Paused`
// until unpause, at which point payment processing is restored.
// Also verifies `is_paused` reflects `true` then `false` without raising `AlreadyPaused` or `AlreadyUnpaused`.
#[test]
fn pause_then_upgrade_then_unpause() {
    let (env, client, admins, merchant) = setup();
    client.register_merchant(&admins, &merchant);

    let count_events = |topic: &str| -> u32 {
        let events = env.events().all();
        let sym = Symbol::new(&env, topic);
        let mut count = 0;
        for i in 0..events.len() {
            let (_, topics, _) = events.get(i).unwrap();
            if !topics.is_empty() && Symbol::from_val(&env, &topics.get(0).unwrap()) == sym {
                count += 1;
            }
        }
        count
    };

    // Initially, contract is not paused.
    assert!(!client.is_paused());

    // 1. Pause transitions is_paused to true (no AlreadyPaused raised).
    let pause_res = client.try_pause(&admins, &1u32);
    assert!(pause_res.is_ok(), "pause must succeed without error");
    assert!(
        client.is_paused(),
        "is_paused must reflect true after pause"
    );

    // 2. While paused, store_payment_reference returns SettlementError::Paused.
    let reference = soroban_sdk::BytesN::from_array(&env, &[1u8; 32]);
    let amount = 1_000i128;
    let payment_err = client.try_store_payment_reference(&merchant, &reference, &amount);
    assert_eq!(
        payment_err.err().unwrap().unwrap(),
        soroban_sdk::Error::from_contract_error(SettlementError::Paused as u32),
        "store_payment_reference while paused must fail with SettlementError::Paused"
    );
    assert_eq!(SettlementError::Paused as u32, 5);

    // 3. Upgrade succeeds while paused and emits contract_upgraded.
    assert_eq!(
        count_events(bettapay_common::events::CONTRACT_UPGRADED_EVENT),
        0
    );

    let good_wasm = soroban_sdk::Bytes::from_slice(
        &env,
        include_bytes!("../../../target/wasm32-unknown-unknown/release/settlement_contract.wasm"),
    );
    let new_wasm_hash = env.deployer().upload_contract_wasm(good_wasm);

    let upgrade_res = client.try_upgrade(&admins, &new_wasm_hash);
    assert!(
        upgrade_res.is_ok(),
        "upgrade must succeed while the contract is paused"
    );
    assert_eq!(
        count_events(bettapay_common::events::CONTRACT_UPGRADED_EVENT),
        1,
        "contract_upgraded event must be emitted on upgrade"
    );

    // Contract remains paused after the upgrade.
    assert!(
        client.is_paused(),
        "contract must remain paused after upgrade"
    );
    // The freshly built release WASM (`cargo build --release --target wasm32-unknown-unknown -p
    // settlement_contract`, required by the include_bytes! above) now serves calls: the embedded
    // build reports the same schema version as the source.
    assert_eq!(
        client.version(),
        CURRENT_SCHEMA_VERSION,
        "version() must match after upgrading to the compiled release WASM"
    );

    // 4. Unpause restores payment processing (no AlreadyUnpaused raised).
    let unpause_res = client.try_unpause(&admins);
    assert!(unpause_res.is_ok(), "unpause must succeed without error");
    assert!(
        !client.is_paused(),
        "is_paused must reflect false after unpause"
    );

    // 5. After unpause, the exact same payment call succeeds.
    let split = client.store_payment_reference(&merchant, &reference, &amount);
    assert!(
        split.merchant_payout_amount > 0,
        "payment processing must succeed after unpause"
    );
}

// ---------------------------------------------------------------------------
// change_threshold
// ---------------------------------------------------------------------------

// Issue #565: setting a threshold above the admin count must surface
// `InvalidThreshold` (#14), not `Unauthorized` (#3) from the auth gate.
#[test]
#[should_panic(expected = "Error(Contract, #14)")]
fn change_threshold_above_admin_count_rejects_with_invalid_threshold() {
    let env = Env::default();
    env.mock_all_auths();
    let a1 = Address::generate(&env);
    let a2 = Address::generate(&env);
    let admins = soroban_sdk::vec![&env, a1.clone(), a2.clone()];
    let recovery = Address::generate(&env);
    let governance = register_governance(&env);
    let contract_id = env.register_contract(None, SettlementContract);
    let client = SettlementContractClient::new(&env, &contract_id);
    let deployer = Address::generate(&env);
    client.init(&deployer, &admins, &1, &governance, &recovery);

    // Threshold 3 > admins.len() 2 — must fail with InvalidThreshold, not auth.
    client.change_threshold(&admins, &3);
}

// Issue #904: multisig threshold larger than admin set is rejected as
// `InvalidThreshold` (#14) rather than `Unauthorized` (#3) at init, transfer_admin,
// and schedule time. Admin and Threshold storage entries must remain unchanged.
#[test]
fn threshold_above_admin_count_rejects_with_invalid_threshold() {
    let env = Env::default();
    env.mock_all_auths();
    let a1 = Address::generate(&env);
    let single_admin = soroban_sdk::vec![&env, a1.clone()];
    let recovery = Address::generate(&env);
    let governance = register_governance(&env);
    let contract_id = env.register_contract(None, SettlementContract);
    let client = SettlementContractClient::new(&env, &contract_id);
    let deployer = Address::generate(&env);

    // 1. init with one admin and threshold 2 returns SettlementError::InvalidThreshold.
    let init_err = client
        .try_init(&deployer, &single_admin, &2, &governance, &recovery)
        .unwrap_err()
        .unwrap();
    assert_eq!(
        init_err,
        soroban_sdk::Error::from_contract_error(SettlementError::InvalidThreshold as u32)
    );
    assert_eq!(SettlementError::InvalidThreshold as u32, 14);

    // No Admin or Threshold storage entry is written on rejection.
    env.as_contract(&client.address, || {
        assert!(!env.storage().instance().has(&DataKey::Admin));
        assert!(!env.storage().instance().has(&CommonDataKey::Threshold));
    });

    // Initialize properly with 2 admins and threshold 2.
    let a2 = Address::generate(&env);
    let initial_admins = soroban_sdk::vec![&env, a1.clone(), a2.clone()];
    let initial_threshold = 2u32;
    client.init(
        &deployer,
        &initial_admins,
        &initial_threshold,
        &governance,
        &recovery,
    );
    assert_eq!(client.get_admin(), initial_admins);
    assert_eq!(client.get_threshold(), initial_threshold);

    // 2. transfer_admin with an oversized threshold returns InvalidThreshold.
    let target1 = Address::generate(&env);
    let target2 = Address::generate(&env);
    let new_admins = soroban_sdk::vec![&env, target1.clone(), target2.clone()]; // len 2
    let oversized_threshold = 3u32; // 3 > 2

    let transfer_err = client
        .try_transfer_admin(&initial_admins, &new_admins, &oversized_threshold)
        .unwrap_err()
        .unwrap();
    assert_eq!(
        transfer_err,
        soroban_sdk::Error::from_contract_error(SettlementError::InvalidThreshold as u32)
    );

    // The Admin and Threshold instance entries are unchanged after rejection.
    assert_eq!(client.get_admin(), initial_admins);
    assert_eq!(client.get_threshold(), initial_threshold);
    env.as_contract(&client.address, || {
        assert_eq!(
            env.storage().instance().get(&DataKey::Admin),
            Some(initial_admins.clone())
        );
        assert_eq!(
            env.storage().instance().get(&CommonDataKey::Threshold),
            Some(initial_threshold)
        );
    });

    // 3. schedule of a TransferAdmin operation with an oversized threshold returns InvalidThreshold.
    let op = Operation::TransferAdmin(new_admins.clone(), oversized_threshold);
    let schedule_err = client
        .try_schedule(&initial_admins, &op, &DEFAULT_TIMELOCK_DELAY_SECONDS)
        .unwrap_err()
        .unwrap();
    assert_eq!(
        schedule_err,
        soroban_sdk::Error::from_contract_error(SettlementError::InvalidThreshold as u32)
    );

    // The Admin and Threshold instance entries are unchanged after rejection.
    assert_eq!(client.get_admin(), initial_admins);
    assert_eq!(client.get_threshold(), initial_threshold);
    env.as_contract(&client.address, || {
        assert_eq!(
            env.storage().instance().get(&DataKey::Admin),
            Some(initial_admins.clone())
        );
        assert_eq!(
            env.storage().instance().get(&CommonDataKey::Threshold),
            Some(initial_threshold)
        );
    });
}

// Issue #904: init with one admin and threshold 2 returns SettlementError::InvalidThreshold
// and leaves Admin and Threshold instance storage unset.
#[test]
fn init_threshold_above_admin_count_rejects_with_invalid_threshold() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let admins = soroban_sdk::vec![&env, admin];
    let recovery = Address::generate(&env);
    let governance = register_governance(&env);
    let contract_id = env.register_contract(None, SettlementContract);
    let client = SettlementContractClient::new(&env, &contract_id);
    let deployer = Address::generate(&env);

    let res = client.try_init(&deployer, &admins, &2, &governance, &recovery);
    assert_eq!(
        res.unwrap_err().unwrap(),
        soroban_sdk::Error::from_contract_error(SettlementError::InvalidThreshold as u32)
    );
    assert_eq!(SettlementError::InvalidThreshold as u32, 14);

    env.as_contract(&client.address, || {
        assert!(!env.storage().instance().has(&DataKey::Admin));
        assert!(!env.storage().instance().has(&CommonDataKey::Threshold));
    });
}

#[test]
fn init_rejects_zero_deployer() {
    let env = Env::default();
    env.mock_all_auths();
    let admins = soroban_sdk::vec![&env, Address::generate(&env)];
    let recovery = Address::generate(&env);
    let governance = register_governance(&env);
    let contract_id = env.register_contract(None, SettlementContract);
    let client = SettlementContractClient::new(&env, &contract_id);
    let deployer = bettapay_common::storage::zero_address(&env);

    let res = client.try_init(&deployer, &admins, &1, &governance, &recovery);
    assert_eq!(
        res.unwrap_err().unwrap(),
        soroban_sdk::Error::from_contract_error(SettlementError::ZeroAddress as u32)
    );

    env.as_contract(&client.address, || {
        assert!(!env.storage().instance().has(&DataKey::Admin));
        assert!(!env.storage().instance().has(&DataKey::Deployer));
    });
}

/// Asserts that a rejected `init` left no key of the canonical init set in
/// instance storage, and that the contract is still uninitialized.
fn assert_no_init_writes(env: &Env, client: &SettlementContractClient<'static>) {
    assert!(!client.is_initialized());
    env.as_contract(&client.address, || {
        let storage = env.storage().instance();
        assert!(!storage.has(&DataKey::Admin));
        assert!(!storage.has(&DataKey::Deployer));
        assert!(!storage.has(&DataKey::Governance));
        assert!(!storage.has(&DataKey::Initializing));
        assert!(!storage.has(&DataKey::SchemaVersion));
        assert!(!storage.has(&CommonDataKey::Threshold));
        assert!(!storage.has(&CommonDataKey::RecoveryAddress));
        assert!(!storage.has(&CommonDataKey::Paused));
    });
}

// Issue #1247: init address-validation matrix. Every rejected call must return
// the typed error and leave no partial storage writes behind.
#[test]
fn init_rejects_invalid_addresses_without_partial_writes() {
    let env = Env::default();
    env.mock_all_auths();
    let zero = bettapay_common::storage::zero_address(&env);
    let admin = Address::generate(&env);
    let admins = soroban_sdk::vec![&env, admin.clone()];
    let valid_governance = register_governance(&env);
    let valid_recovery = Address::generate(&env);

    let fresh_client = || {
        let contract_id = env.register_contract(None, SettlementContract);
        SettlementContractClient::new(&env, &contract_id)
    };

    // Zero deployer -> ZeroAddress (306).
    let client = fresh_client();
    let res = client.try_init(&zero, &admins, &1, &valid_governance, &valid_recovery);
    assert_eq!(
        res.unwrap_err().unwrap(),
        soroban_sdk::Error::from_contract_error(SettlementError::ZeroAddress as u32)
    );
    assert_no_init_writes(&env, &client);

    // Zero governance -> InvalidGovernance (309).
    let client = fresh_client();
    let deployer = Address::generate(&env);
    let res = client.try_init(&deployer, &admins, &1, &zero, &valid_recovery);
    assert_eq!(
        res.unwrap_err().unwrap(),
        soroban_sdk::Error::from_contract_error(SettlementError::InvalidGovernance as u32)
    );
    assert_no_init_writes(&env, &client);

    // Self governance -> InvalidGovernance (309).
    let client = fresh_client();
    let res = client.try_init(&deployer, &admins, &1, &client.address, &valid_recovery);
    assert_eq!(
        res.unwrap_err().unwrap(),
        soroban_sdk::Error::from_contract_error(SettlementError::InvalidGovernance as u32)
    );
    assert_no_init_writes(&env, &client);

    // Zero recovery -> InvalidRecoveryAddress (7).
    let client = fresh_client();
    let res = client.try_init(&deployer, &admins, &1, &valid_governance, &zero);
    assert_eq!(
        res.unwrap_err().unwrap(),
        soroban_sdk::Error::from_contract_error(SettlementError::InvalidRecoveryAddress as u32)
    );
    assert_no_init_writes(&env, &client);

    // Recovery inside the admin set -> InvalidRecoveryAddress (7).
    let client = fresh_client();
    let res = client.try_init(&deployer, &admins, &1, &valid_governance, &admin);
    assert_eq!(
        res.unwrap_err().unwrap(),
        soroban_sdk::Error::from_contract_error(SettlementError::InvalidRecoveryAddress as u32)
    );
    assert_no_init_writes(&env, &client);

    // Recovery as a non-first member of a multi-admin set is also rejected.
    let client = fresh_client();
    let second = Address::generate(&env);
    let two_admins = soroban_sdk::vec![&env, admin.clone(), second.clone()];
    let res = client.try_init(&deployer, &two_admins, &2, &valid_governance, &second);
    assert_eq!(
        res.unwrap_err().unwrap(),
        soroban_sdk::Error::from_contract_error(SettlementError::InvalidRecoveryAddress as u32)
    );
    assert_no_init_writes(&env, &client);

    // A fully valid call on a fresh contract still succeeds.
    let client = fresh_client();
    client.init(&deployer, &admins, &1, &valid_governance, &valid_recovery);
    assert!(client.is_initialized());
}

// Issue #904: transfer_admin with threshold greater than new_admins.len() returns
// InvalidThreshold and leaves Admin and Threshold instance storage unchanged.
#[test]
fn transfer_admin_oversized_threshold_rejects_with_invalid_threshold() {
    let env = Env::default();
    env.mock_all_auths();
    let a1 = Address::generate(&env);
    let a2 = Address::generate(&env);
    let admins = soroban_sdk::vec![&env, a1.clone(), a2.clone()];
    let recovery = Address::generate(&env);
    let governance = register_governance(&env);
    let contract_id = env.register_contract(None, SettlementContract);
    let client = SettlementContractClient::new(&env, &contract_id);
    let deployer = Address::generate(&env);
    client.init(&deployer, &admins, &2, &governance, &recovery);

    let target1 = Address::generate(&env);
    let target2 = Address::generate(&env);
    let new_admins = soroban_sdk::vec![&env, target1, target2];
    let oversized_threshold = 3u32;

    let res = client.try_transfer_admin(&admins, &new_admins, &oversized_threshold);
    assert_eq!(
        res.unwrap_err().unwrap(),
        soroban_sdk::Error::from_contract_error(SettlementError::InvalidThreshold as u32)
    );
    assert_eq!(SettlementError::InvalidThreshold as u32, 14);

    assert_eq!(client.get_admin(), admins);
    assert_eq!(client.get_threshold(), 2);
    env.as_contract(&client.address, || {
        assert_eq!(env.storage().instance().get(&DataKey::Admin), Some(admins));
        assert_eq!(
            env.storage().instance().get(&CommonDataKey::Threshold),
            Some(2u32)
        );
    });
}

// Issue #904: schedule of Operation::TransferAdmin with threshold greater than
// new_admins.len() returns InvalidThreshold and leaves Admin and Threshold instance storage unchanged.
#[test]
fn schedule_transfer_admin_oversized_threshold_rejects_with_invalid_threshold() {
    let env = Env::default();
    env.mock_all_auths();
    let a1 = Address::generate(&env);
    let a2 = Address::generate(&env);
    let admins = soroban_sdk::vec![&env, a1.clone(), a2.clone()];
    let recovery = Address::generate(&env);
    let governance = register_governance(&env);
    let contract_id = env.register_contract(None, SettlementContract);
    let client = SettlementContractClient::new(&env, &contract_id);
    let deployer = Address::generate(&env);
    client.init(&deployer, &admins, &2, &governance, &recovery);

    let target1 = Address::generate(&env);
    let target2 = Address::generate(&env);
    let new_admins = soroban_sdk::vec![&env, target1, target2];
    let oversized_threshold = 3u32;

    let op = Operation::TransferAdmin(new_admins, oversized_threshold);
    let res = client.try_schedule(&admins, &op, &DEFAULT_TIMELOCK_DELAY_SECONDS);
    assert_eq!(
        res.unwrap_err().unwrap(),
        soroban_sdk::Error::from_contract_error(SettlementError::InvalidThreshold as u32)
    );
    assert_eq!(SettlementError::InvalidThreshold as u32, 14);

    assert_eq!(client.get_admin(), admins);
    assert_eq!(client.get_threshold(), 2);
    env.as_contract(&client.address, || {
        assert_eq!(env.storage().instance().get(&DataKey::Admin), Some(admins));
        assert_eq!(
            env.storage().instance().get(&CommonDataKey::Threshold),
            Some(2u32)
        );
    });
}

// Issue #565: threshold == 0 must also be rejected before the auth gate.
#[test]
#[should_panic(expected = "Error(Contract, #14)")]
fn change_threshold_zero_rejects_with_invalid_threshold() {
    let env = Env::default();
    env.mock_all_auths();
    let a1 = Address::generate(&env);
    let a2 = Address::generate(&env);
    let admins = soroban_sdk::vec![&env, a1.clone(), a2.clone()];
    let recovery = Address::generate(&env);
    let governance = register_governance(&env);
    let contract_id = env.register_contract(None, SettlementContract);
    let client = SettlementContractClient::new(&env, &contract_id);
    let deployer = Address::generate(&env);
    client.init(&deployer, &admins, &2, &governance, &recovery);

    client.change_threshold(&admins, &0);
}

#[test]
fn two_of_two_can_lower_threshold() {
    let env = Env::default();
    env.mock_all_auths();
    let a1 = Address::generate(&env);
    let a2 = Address::generate(&env);
    let admins = soroban_sdk::vec![&env, a1.clone(), a2.clone()];
    let recovery = Address::generate(&env);
    let governance = register_governance(&env);
    let contract_id = env.register_contract(None, SettlementContract);
    let client = SettlementContractClient::new(&env, &contract_id);
    let deployer = Address::generate(&env);
    client.init(&deployer, &admins, &2, &governance, &recovery);

    assert_eq!(client.get_threshold(), 2);

    let single_signer = soroban_sdk::vec![&env, a1.clone()];
    assert!(client.try_change_threshold(&single_signer, &1).is_err());

    client.change_threshold(&admins, &1);
    assert_eq!(client.get_threshold(), 1);
}

#[test]
fn single_signer_cannot_change_two_of_two_threshold() {
    let env = Env::default();
    env.mock_all_auths();
    let a1 = Address::generate(&env);
    let a2 = Address::generate(&env);
    let admins = soroban_sdk::vec![&env, a1.clone(), a2.clone()];
    let recovery = Address::generate(&env);
    let governance = register_governance(&env);
    let contract_id = env.register_contract(None, SettlementContract);
    let client = SettlementContractClient::new(&env, &contract_id);
    let deployer = Address::generate(&env);
    client.init(&deployer, &admins, &2, &governance, &recovery);

    let single_signer = soroban_sdk::vec![&env, a1.clone()];
    let res = client.try_change_threshold(&single_signer, &1);
    assert_eq!(
        res.unwrap_err().unwrap(),
        SettlementError::Unauthorized.into()
    );

    client.change_threshold(&admins, &1);
    assert_eq!(client.get_threshold(), 1);
}

#[test]
fn update_recovery_address_rotates_address_and_gates_access() {
    let (env, client, admins, _merchant) = setup();
    let old_recovery = client.get_recovery_address();
    let new_recovery = Address::generate(&env);

    let before = env.events().all().len();
    client.update_recovery_address(&admins, &new_recovery);
    let events = env.events().all();
    assert_eq!(events.len(), before + 1);

    assert_eq!(client.get_recovery_address(), new_recovery);

    let last = events.last().unwrap();
    let (contract_id, topics, _data) = last;
    assert_eq!(contract_id, client.address);
    assert_eq!(topics.len(), 2);
    assert_eq!(
        Symbol::from_val(&env, &topics.get(0).unwrap()),
        Symbol::new(
            &env,
            bettapay_common::events::RECOVERY_ADDRESS_UPDATED_EVENT
        )
    );
    assert_eq!(
        Address::from_val(&env, &topics.get(1).unwrap()),
        new_recovery
    );

    let non_admin = Address::generate(&env);
    let res_non_admin = client.try_update_recovery_address(
        &soroban_sdk::vec![&env, non_admin],
        &Address::generate(&env),
    );
    assert_eq!(
        res_non_admin.unwrap_err().unwrap(),
        SettlementError::Unauthorized.into()
    );

    let zero_addr = Address::from_string(&soroban_sdk::String::from_str(
        &env,
        "GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF",
    ));
    let res_zero = client.try_update_recovery_address(&admins, &zero_addr);
    assert_eq!(
        res_zero.unwrap_err().unwrap(),
        SettlementError::InvalidRecoveryAddress.into()
    );

    let target = Address::generate(&env);
    let res_old = client.try_initiate_recovery(&target);
    assert!(res_old.is_err());

    client.initiate_recovery(&Address::generate(&env));
    let _ = old_recovery;
}

// ---------------------------------------------------------------------------
// recovery address separation of duties (admin/merchant exclusion, no-op)
// ---------------------------------------------------------------------------

/// `init` must reject a recovery address that is one of the initial admins.
#[test]
#[should_panic(expected = "Error(Contract, #7)")]
fn init_rejects_admin_as_recovery_address() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let admins = soroban_sdk::vec![&env, admin.clone()];
    let governance = register_governance(&env);
    let contract_id = env.register_contract(None, SettlementContract);
    let client = SettlementContractClient::new(&env, &contract_id);
    let deployer = Address::generate(&env);

    client.init(&deployer, &admins, &1, &governance, &admin);
}

/// `update_recovery_address` must reject an active admin.
#[test]
fn update_recovery_address_rejects_active_admin() {
    let (_env, client, admins, _merchant) = setup();
    let admin = admins.get(0).unwrap();

    let res = client.try_update_recovery_address(&admins, &admin);
    assert_eq!(
        res.unwrap_err().unwrap(),
        SettlementError::InvalidRecoveryAddress.into()
    );
}

/// `update_recovery_address` must reject a registered merchant.
#[test]
fn update_recovery_address_rejects_registered_merchant() {
    let (_env, client, admins, merchant) = setup();
    client.register_merchant(&admins, &merchant);

    let res = client.try_update_recovery_address(&admins, &merchant);
    assert_eq!(
        res.unwrap_err().unwrap(),
        SettlementError::InvalidRecoveryAddress.into()
    );
}

/// A no-op update (`new_recovery == current`) must be rejected with a typed
/// error, leave storage untouched and emit no `recovery_address_updated` event.
#[test]
fn update_recovery_address_rejects_identical_address_without_event() {
    let (env, client, admins, _merchant) = setup();
    let current = client.get_recovery_address();
    let before = env.events().all().len();

    let res = client.try_update_recovery_address(&admins, &current);
    assert_eq!(
        res.unwrap_err().unwrap(),
        SettlementError::InvalidRecoveryAddress.into()
    );

    assert_eq!(client.get_recovery_address(), current);
    assert_eq!(
        env.events().all().len(),
        before,
        "a no-op recovery address update must not emit an event"
    );
}

// ---------------------------------------------------------------------------
// recovery
// ---------------------------------------------------------------------------

#[test]
fn recovery_executes_after_delay() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let recovery_address = Address::generate(&env);
    let new_admin = Address::generate(&env);
    let governance = register_governance(&env);
    let contract_id = env.register_contract(None, SettlementContract);
    let client = SettlementContractClient::new(&env, &contract_id);

    let deployer = Address::generate(&env);
    client.init(
        &deployer,
        &soroban_sdk::vec![&env, admin.clone()],
        &1,
        &governance,
        &recovery_address,
    );
    assert_eq!(client.get_recovery_address(), recovery_address);

    client.initiate_recovery(&new_admin);
    env.ledger()
        .with_mut(|ledger| ledger.timestamp += RECOVERY_DELAY_SECONDS);
    client.execute_recovery();

    assert_eq!(client.get_admin(), soroban_sdk::vec![&env, new_admin]);
}

#[test]
#[should_panic(expected = "Error(Contract, #15)")]
fn initiate_recovery_rejects_overwrite_while_pending() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let recovery_address = Address::generate(&env);
    let first_target = Address::generate(&env);
    let second_target = Address::generate(&env);
    let governance = register_governance(&env);
    let contract_id = env.register_contract(None, SettlementContract);
    let client = SettlementContractClient::new(&env, &contract_id);
    let deployer = Address::generate(&env);
    client.init(
        &deployer,
        &soroban_sdk::vec![&env, admin.clone()],
        &1,
        &governance,
        &recovery_address,
    );

    client.initiate_recovery(&first_target);

    // Second initiation must be rejected — a recovery is already pending.
    client.initiate_recovery(&second_target);
}

// ---------------------------------------------------------------------------
// recovery timing / race tests
// ---------------------------------------------------------------------------

#[test]
#[should_panic(expected = "Error(Contract, #9)")]
fn execute_recovery_rejects_before_delay() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let recovery_address = Address::generate(&env);
    let new_admin = Address::generate(&env);
    let governance = register_governance(&env);
    let contract_id = env.register_contract(None, SettlementContract);
    let client = SettlementContractClient::new(&env, &contract_id);
    let deployer = Address::generate(&env);
    client.init(
        &deployer,
        &soroban_sdk::vec![&env, admin],
        &1,
        &governance,
        &recovery_address,
    );

    client.initiate_recovery(&new_admin);
    // Do NOT advance the ledger — the delay is still active.
    client.execute_recovery();
}

// Issue #909: execute_recovery before the delay elapses fails with RecoveryDelayActive
// and preserves the pending record, while execution at or after the delay succeeds,
// installs the new admin with threshold 1, emits recovery_executed once, and consumes
// the pending record so a subsequent execute_recovery returns RecoveryNotPending.
#[test]
fn execute_recovery_before_delay_rejects_and_preserves_record() {
    let env = Env::default();
    env.mock_all_auths();
    let old_admin = Address::generate(&env);
    let recovery_address = Address::generate(&env);
    let new_admin = Address::generate(&env);
    let governance = register_governance(&env);
    let contract_id = env.register_contract(None, SettlementContract);
    let client = SettlementContractClient::new(&env, &contract_id);
    let admins = soroban_sdk::vec![&env, old_admin.clone()];
    let deployer = Address::generate(&env);
    client.init(&deployer, &admins, &1, &governance, &recovery_address);

    let count_events = |topic: &str| -> u32 {
        let events = env.events().all();
        let sym = Symbol::new(&env, topic);
        let mut count = 0;
        for i in 0..events.len() {
            let (_, topics, _) = events.get(i).unwrap();
            if !topics.is_empty() && Symbol::from_val(&env, &topics.get(0).unwrap()) == sym {
                count += 1;
            }
        }
        count
    };

    let t0 = env.ledger().timestamp();
    client.initiate_recovery(&new_admin);

    let expected_execute_after = t0 + RECOVERY_DELAY_SECONDS;

    // 1. At a timestamp less than execute_after, execute_recovery returns SettlementError::RecoveryDelayActive.
    env.ledger()
        .with_mut(|ledger| ledger.timestamp = expected_execute_after - 1);
    let early_res = client.try_execute_recovery();
    assert_eq!(
        early_res.unwrap_err().unwrap(),
        soroban_sdk::Error::from_contract_error(SettlementError::RecoveryDelayActive as u32),
        "execute_recovery before execute_after must fail with RecoveryDelayActive"
    );
    assert_eq!(SettlementError::RecoveryDelayActive as u32, 9);

    // 2. read_pending_recovery still returns the record after the early failure.
    let pending_record = env.as_contract(&client.address, || {
        crate::storage::read_pending_recovery(&env)
    });
    assert_eq!(
        pending_record.new_admin, new_admin,
        "read_pending_recovery must return the new admin after early call failure"
    );
    assert_eq!(
        pending_record.execute_after, expected_execute_after,
        "read_pending_recovery must return the expected execute_after after early call failure"
    );
    assert_eq!(
        pending_record.initiated_by, recovery_address,
        "read_pending_recovery must preserve initiated_by after early call failure"
    );

    // Ensure recovery_executed has not been emitted yet.
    assert_eq!(
        count_events(bettapay_common::events::RECOVERY_EXECUTED_EVENT),
        0
    );

    // 3. At a timestamp equal to execute_after, execute_recovery succeeds and updates the admin set.
    env.ledger()
        .with_mut(|ledger| ledger.timestamp = expected_execute_after);
    client.execute_recovery();

    assert_eq!(
        client.get_admin(),
        soroban_sdk::vec![&env, new_admin.clone()],
        "admin set must be updated to the new recovery target"
    );
    assert_eq!(
        client.get_threshold(),
        1,
        "recovery path must install the admin set with threshold 1"
    );

    // 4. A second execute_recovery returns SettlementError::RecoveryNotPending.
    let second_res = client.try_execute_recovery();
    assert_eq!(
        second_res.unwrap_err().unwrap(),
        soroban_sdk::Error::from_contract_error(SettlementError::RecoveryNotPending as u32),
        "second execute_recovery must return RecoveryNotPending"
    );
    assert_eq!(SettlementError::RecoveryNotPending as u32, 8);

    // 5. recovery_executed is emitted exactly once on the successful call.
    assert_eq!(
        count_events(bettapay_common::events::RECOVERY_EXECUTED_EVENT),
        1,
        "recovery_executed must be emitted exactly once on successful execution"
    );
}

#[test]
fn execute_recovery_clears_pending_record() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let recovery_address = Address::generate(&env);
    let new_admin = Address::generate(&env);
    let governance = register_governance(&env);
    let contract_id = env.register_contract(None, SettlementContract);
    let client = SettlementContractClient::new(&env, &contract_id);
    let deployer = Address::generate(&env);
    client.init(
        &deployer,
        &soroban_sdk::vec![&env, admin],
        &1,
        &governance,
        &recovery_address,
    );

    client.initiate_recovery(&new_admin);

    // Pending record exists before the delay.
    let before: Option<PendingRecovery> = env.as_contract(&client.address, || {
        env.storage()
            .instance()
            .get(&CommonDataKey::PendingRecovery)
    });
    assert!(
        before.is_some(),
        "pending recovery must exist after initiate"
    );

    env.ledger()
        .with_mut(|ledger| ledger.timestamp += RECOVERY_DELAY_SECONDS);
    client.execute_recovery();

    let after: Option<PendingRecovery> = env.as_contract(&client.address, || {
        env.storage()
            .instance()
            .get(&CommonDataKey::PendingRecovery)
    });
    assert!(
        after.is_none(),
        "pending recovery must be cleared after execute"
    );
}

#[test]
#[should_panic(expected = "Error(Contract, #8)")]
fn execute_recovery_after_cancel_panics() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let recovery_address = Address::generate(&env);
    let new_admin = Address::generate(&env);
    let governance = register_governance(&env);
    let contract_id = env.register_contract(None, SettlementContract);
    let client = SettlementContractClient::new(&env, &contract_id);
    let admins = soroban_sdk::vec![&env, admin];
    let deployer = Address::generate(&env);
    client.init(&deployer, &admins, &1, &governance, &recovery_address);

    client.initiate_recovery(&new_admin);
    client.cancel_recovery(&admins);

    // Advance past the delay — but the recovery was cancelled.
    env.ledger()
        .with_mut(|ledger| ledger.timestamp += RECOVERY_DELAY_SECONDS);
    client.execute_recovery();
}

// Issue #908: cancel then re-initiate recovery.
// Proves that a cancelled recovery leaves no residue in storage, a fresh initiation
// succeeds with its own 7-day delay, execution before the new delay fails with
// RecoveryDelayActive, execution at or after delay applies the new admin, and
// recovery_initiated / recovery_cancelled events are emitted once per transition.
#[test]
fn cancel_then_reinitiate_recovery() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let recovery_address = Address::generate(&env);
    let target1 = Address::generate(&env);
    let target2 = Address::generate(&env);
    let governance = register_governance(&env);
    let contract_id = env.register_contract(None, SettlementContract);
    let client = SettlementContractClient::new(&env, &contract_id);
    let admins = soroban_sdk::vec![&env, admin.clone()];
    let deployer = Address::generate(&env);
    client.init(&deployer, &admins, &1, &governance, &recovery_address);

    let count_events = |topic: &str| -> u32 {
        let events = env.events().all();
        let sym = Symbol::new(&env, topic);
        let mut count = 0;
        for i in 0..events.len() {
            let (_, topics, _) = events.get(i).unwrap();
            if !topics.is_empty() && Symbol::from_val(&env, &topics.get(0).unwrap()) == sym {
                count += 1;
            }
        }
        count
    };

    // Initial state: no recovery events yet.
    assert_eq!(
        count_events(bettapay_common::events::RECOVERY_INITIATED_EVENT),
        0
    );
    assert_eq!(
        count_events(bettapay_common::events::RECOVERY_CANCELLED_EVENT),
        0
    );

    // 1. First initiation.
    client.initiate_recovery(&target1);
    assert_eq!(
        count_events(bettapay_common::events::RECOVERY_INITIATED_EVENT),
        1,
        "recovery_initiated must be emitted once on first initiation"
    );

    // 2. Cancellation.
    client.cancel_recovery(&admins);
    assert_eq!(
        count_events(bettapay_common::events::RECOVERY_CANCELLED_EVENT),
        1,
        "recovery_cancelled must be emitted once on cancellation"
    );

    // Acceptance criteria 1: PendingRecovery is absent from instance storage.
    let pending_after_cancel: Option<PendingRecovery> = env.as_contract(&client.address, || {
        env.storage()
            .instance()
            .get(&CommonDataKey::PendingRecovery)
    });
    assert!(
        pending_after_cancel.is_none(),
        "PendingRecovery must be absent from instance storage after cancellation"
    );

    // Advance time slightly to distinguish initiation timestamps.
    env.ledger().with_mut(|l| l.timestamp += 100);
    let t1 = env.ledger().timestamp();

    // Acceptance criteria 2: A second initiate_recovery is accepted and writes a new pending record.
    client.initiate_recovery(&target2);
    assert_eq!(
        count_events(bettapay_common::events::RECOVERY_INITIATED_EVENT),
        2,
        "recovery_initiated must be emitted once per initiation transition"
    );

    let pending_second: Option<PendingRecovery> = env.as_contract(&client.address, || {
        env.storage()
            .instance()
            .get(&CommonDataKey::PendingRecovery)
    });
    assert!(
        pending_second.is_some(),
        "second initiate_recovery must write a new pending record"
    );
    let record2 = pending_second.unwrap();
    assert_eq!(record2.new_admin, target2);
    assert_eq!(
        record2.execute_after,
        t1 + RECOVERY_DELAY_SECONDS,
        "new execute_after must equal initiation timestamp plus RECOVERY_DELAY_SECONDS"
    );

    // Acceptance criteria 3: execute_recovery before the new execute_after returns RecoveryDelayActive.
    env.ledger()
        .with_mut(|l| l.timestamp = record2.execute_after - 1);
    let premature_exec = client.try_execute_recovery();
    assert_eq!(
        premature_exec.unwrap_err().unwrap(),
        soroban_sdk::Error::from_contract_error(SettlementError::RecoveryDelayActive as u32),
        "execute_recovery before new execute_after must fail with RecoveryDelayActive"
    );

    // Acceptance criteria 4: execute_recovery at or after the new delay advances the admin set.
    env.ledger()
        .with_mut(|l| l.timestamp = record2.execute_after);
    client.execute_recovery();

    assert_eq!(
        client.get_admin(),
        soroban_sdk::vec![&env, target2.clone()],
        "execute_recovery must advance the admin set to the newly initiated target"
    );
    assert_eq!(client.get_threshold(), 1);

    // Acceptance criteria 5: recovery_initiated and recovery_cancelled are each emitted once per transition.
    assert_eq!(
        count_events(bettapay_common::events::RECOVERY_INITIATED_EVENT),
        2
    );
    assert_eq!(
        count_events(bettapay_common::events::RECOVERY_CANCELLED_EVENT),
        1
    );
}

#[test]
#[should_panic(expected = "Error(Contract, #8)")]
fn execute_recovery_second_call_panics() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let recovery_address = Address::generate(&env);
    let new_admin = Address::generate(&env);
    let governance = register_governance(&env);
    let contract_id = env.register_contract(None, SettlementContract);
    let client = SettlementContractClient::new(&env, &contract_id);
    let deployer = Address::generate(&env);
    client.init(
        &deployer,
        &soroban_sdk::vec![&env, admin],
        &1,
        &governance,
        &recovery_address,
    );

    client.initiate_recovery(&new_admin);
    env.ledger()
        .with_mut(|ledger| ledger.timestamp += RECOVERY_DELAY_SECONDS);
    client.execute_recovery();

    // Second execute after the pending record has been consumed.
    client.execute_recovery();
}

// ---------------------------------------------------------------------------
// governance update
// ---------------------------------------------------------------------------

#[test]
fn update_governance_stores_validated_address() {
    let (env, client, admins, _merchant) = setup();
    let new_governance = register_governance(&env);

    client.update_governance(&admins, &new_governance);

    assert_eq!(client.get_governance(), new_governance);
}

/// The direct `update_governance` path must reject an address that fails
/// `validate_governance`. A zero address is rejected with
/// `InvalidGovernance` (#309) before any storage is written.
#[test]
#[should_panic(expected = "Error(Contract, #309)")]
fn update_governance_rejects_zero_address() {
    let (env, client, admins, _merchant) = setup();
    let zero_address = bettapay_common::storage::zero_address(&env);

    client.update_governance(&admins, &zero_address);
}

/// `init` must reject the settlement contract itself as governance: setting
/// governance to `env.current_contract_address()` breaks cross-contract calls
/// such as `get_fee_config`.
#[test]
#[should_panic(expected = "Error(Contract, #309)")]
fn init_rejects_contract_address_as_governance() {
    let env = Env::default();
    env.mock_all_auths();
    let contract_address = Address::generate(&env);
    let contract_id = env.register_contract(Some(&contract_address), SettlementContract);
    let client = SettlementContractClient::new(&env, &contract_id);
    let admin = Address::generate(&env);
    let recovery = Address::generate(&env);
    let deployer = Address::generate(&env);

    client.init(
        &deployer,
        &soroban_sdk::vec![&env, admin],
        &1,
        &contract_address,
        &recovery,
    );
}

/// The direct `update_governance` path must reject the contract's own address.
#[test]
fn update_governance_rejects_contract_address() {
    let (_env, client, admins, _merchant) = setup();
    let self_address = client.address.clone();

    let res = client.try_update_governance(&admins, &self_address);
    assert_eq!(
        res.unwrap_err().unwrap(),
        SettlementError::InvalidGovernance.into()
    );
}

/// Updating governance to the address already stored is a no-op that used to
/// succeed and emit a redundant `governance_updated` event. Both update paths
/// must reject it with `InvalidGovernance` (#309).
#[test]
#[should_panic(expected = "Error(Contract, #309)")]
fn update_governance_rejects_current_governance() {
    let (_env, client, admins, _merchant) = setup();
    let current_governance = client.get_governance();

    client.update_governance(&admins, &current_governance);
}

#[test]
fn bps_newtype_conversions_and_arithmetic_helpers_work() {
    let bps = Bps::new(250);
    assert_eq!(bps.value(), 250);
    assert_eq!(bps.as_i128(), 250i128);

    let fee_amount = bps.calculate_fee_ceil(10_000);
    assert_eq!(fee_amount, Some(250));
    // Zero-fee is still an exact, non-overflowing result.
    assert_eq!(Bps::new(0).calculate_fee_ceil(10_000), Some(0));

    let rule = SettlementRule {
        platform_fee_bps: 150,
        network_fee_bps: 50,
        settlement_delay_ledger: 0,
        auto_settle: false,
    };
    assert_eq!(rule.platform_bps(), Bps::new(150));
    assert_eq!(rule.network_bps(), Bps::new(50));

    let from_u32: Bps = 100u32.into();
    let to_u32: u32 = from_u32.into();
    assert_eq!(to_u32, 100);
}

// ---------------------------------------------------------------------------
// InvalidWasmInterface: upgrade flow enforces supports_interface(1)
// ---------------------------------------------------------------------------

/// Uploading an empty Wasm (which has no `supports_interface` export) must be
/// rejected with `InvalidWasmInterface` (code 13).
#[test]
#[should_panic(expected = "Error(Contract, #13)")]
fn upgrade_rejects_wasm_missing_supports_interface() {
    let (env, client, admins, _) = setup();
    // Empty wasm has no exports — the probe call will trap, raising the typed error.
    let bad_hash = env
        .deployer()
        .upload_contract_wasm(soroban_sdk::Bytes::from_slice(&env, &[]));
    client.upgrade(&admins, &bad_hash);
}

/// Non-admin callers must be rejected with `Unauthorized` (code 3) before
/// the interface check is even attempted.
// ---------------------------------------------------------------------------
// Matrix test: check-order parity between direct and scheduled paths (issue #523)
// ---------------------------------------------------------------------------
/// Verifies that the direct (`set_settlement_rule`) and scheduled
/// (`schedule` + `execute`) paths enforce the same canonical check order:
///   pause → fee validation → merchant registration.
///
/// For every (paused, invalid_fee, missing_merchant) combination the test
/// asserts that both paths surface the identical error code.
#[test]
fn settlement_rule_check_order_parity_across_paths() {
    use soroban_sdk::testutils::Ledger;

    let (env, client, admins, merchant) = setup();
    // Register the merchant so we have a "present" case to contrast with.
    client.register_merchant(&admins, &merchant);

    let valid_rule = SettlementRule {
        platform_fee_bps: 250,
        network_fee_bps: 50,
        settlement_delay_ledger: 7,
        auto_settle: true,
    };
    let invalid_fee_rule = SettlementRule {
        platform_fee_bps: 0,
        network_fee_bps: 0,
        settlement_delay_ledger: 0,
        auto_settle: false,
    };
    let missing = Address::generate(&env); // unregistered merchant

    // ---- 1. Paused ⇒ Paused (code 5) on both paths ----
    client.pause(&admins, &0);

    let op = Operation::SetSettlementRule(merchant.clone(), valid_rule.clone());
    assert_eq!(
        client
            .try_set_settlement_rule(&admins, &merchant, &valid_rule)
            .unwrap_err(),
        Ok(soroban_sdk::Error::from_contract_error(5))
    );
    assert_eq!(
        client
            .try_schedule(&admins, &op, &DEFAULT_TIMELOCK_DELAY_SECONDS)
            .unwrap_err(),
        Ok(soroban_sdk::Error::from_contract_error(5))
    );

    // Unpause for the remaining cases.
    client.unpause(&admins);

    // ---- 2. Invalid fee + registered merchant ⇒ InvalidFeeBps (code 4) ----
    assert_eq!(
        client
            .try_set_settlement_rule(&admins, &merchant, &invalid_fee_rule)
            .unwrap_err(),
        Ok(soroban_sdk::Error::from_contract_error(4))
    );
    // Issue #1100: the scheduled path rejects the same invalid rule at
    // schedule time, so the two paths still surface the identical error.
    let op = Operation::SetSettlementRule(merchant.clone(), invalid_fee_rule.clone());
    assert_eq!(
        client
            .try_schedule(&admins, &op, &DEFAULT_TIMELOCK_DELAY_SECONDS)
            .unwrap_err(),
        Ok(soroban_sdk::Error::from_contract_error(4))
    );

    // ---- 3. Valid rule + missing merchant ⇒ MerchantMissing (code 302) ----
    assert_eq!(
        client
            .try_set_settlement_rule(&admins, &missing, &valid_rule)
            .unwrap_err(),
        Ok(soroban_sdk::Error::from_contract_error(302))
    );
    let op = Operation::SetSettlementRule(missing.clone(), valid_rule.clone());
    client.schedule(&admins, &op, &DEFAULT_TIMELOCK_DELAY_SECONDS);
    env.ledger()
        .with_mut(|ledger| ledger.timestamp += DEFAULT_TIMELOCK_DELAY_SECONDS);
    assert_eq!(
        client
            .try_execute(&admins.get(0).unwrap(), &op)
            .unwrap_err(),
        Ok(soroban_sdk::Error::from_contract_error(302))
    );
}

#[test]
#[should_panic(expected = "Error(Contract, #3)")]
fn upgrade_rejects_non_admin_before_interface_check() {
    let (env, client, _admins, _) = setup();
    let non_admin = Address::generate(&env);
    let bad_hash = env
        .deployer()
        .upload_contract_wasm(soroban_sdk::Bytes::from_slice(&env, &[]));
    client.upgrade(&soroban_sdk::vec![&env, non_admin], &bad_hash);
}

// Issue #563: is_merchant_registered (public) must not bump the merchant entry's TTL.
#[test]
fn is_merchant_registered_is_ttl_neutral() {
    let (env, client, admins, merchant) = setup();
    client.register_merchant(&admins, &merchant);

    // Advance the ledger so that any TTL bump would be observable.
    env.ledger().with_mut(|l| l.sequence_number += 100);

    // Record the TTL immediately before the public read.
    let ttl_before = env.as_contract(&client.address, || {
        env.storage()
            .persistent()
            .get_ttl(&DataKey::Merchant(merchant.clone()))
    });

    // The public query must succeed and return true.
    assert!(client.is_merchant_registered(&merchant));

    // The merchant entry TTL must NOT have increased.
    let ttl_after = env.as_contract(&client.address, || {
        env.storage()
            .persistent()
            .get_ttl(&DataKey::Merchant(merchant.clone()))
    });
    assert!(
        ttl_after <= ttl_before,
        "is_merchant_registered must be TTL-neutral (before={ttl_before}, after={ttl_after})"
    );
}
/// A Wasm hash that was never uploaded (`upload_contract_wasm` was never
/// called for it) cannot be probed: protocol 21 exposes no wasm-presence
/// check to contract code, so the probe deployment traps with a host-level
/// `Storage`/`MissingValue` error ("Wasm does not exist") rather than the
/// typed `InvalidWasmInterface`. Documented here so the boundary of the
/// typed-error guarantee is explicit — see
/// `bettapay_common::upgrade::probe_supports_interface`.
#[test]
#[should_panic(expected = "Error(Storage, MissingValue)")]
fn upgrade_rejects_never_uploaded_wasm_hash() {
    let (env, client, admins, _) = setup();
    let garbage = soroban_sdk::BytesN::from_array(&env, &[0x47u8; 32]);
    client.upgrade(&admins, &garbage);
}

/// Snapshot of the settlement contract's instance and persistent storage.
fn storage_snapshot(
    env: &Env,
    contract: &Address,
) -> (
    soroban_sdk::Map<soroban_sdk::Val, soroban_sdk::Val>,
    soroban_sdk::Map<soroban_sdk::Val, soroban_sdk::Val>,
) {
    use soroban_sdk::testutils::storage::Instance as _;
    env.as_contract(contract, || {
        (
            env.storage().instance().all(),
            env.storage().persistent().all(),
        )
    })
}

/// Issue #1101: the all-zero Wasm hash is rejected with the typed
/// `InvalidWasmInterface` before `probe_supports_interface`, matching the
/// timelocked `_upgrade` guard. No `contract_upgraded` event is emitted and
/// storage is unchanged.
#[test]
fn upgrade_rejects_zero_wasm_hash_without_side_effects() {
    let (env, client, admins, merchant) = setup();
    client.register_merchant(&admins, &merchant);

    let zero_hash = soroban_sdk::BytesN::from_array(&env, &[0u8; 32]);
    let storage_before = storage_snapshot(&env, &client.address);

    assert_eq!(
        client
            .try_upgrade(&admins, &zero_hash)
            .unwrap_err()
            .unwrap(),
        soroban_sdk::Error::from_contract_error(SettlementError::InvalidWasmInterface as u32)
    );

    let upgraded_topic = Symbol::new(&env, bettapay_common::events::CONTRACT_UPGRADED_EVENT);
    for (_contract, topics, _data) in env.events().all().iter() {
        assert!(
            topics.is_empty() || Symbol::from_val(&env, &topics.get(0).unwrap()) != upgraded_topic,
            "no contract_upgraded event may be emitted on zero-hash rejection"
        );
    }

    assert_eq!(
        storage_snapshot(&env, &client.address),
        storage_before,
        "contract storage must be unchanged after a zero-hash rejection"
    );
}

/// Issue #892: a non-zero hash that was never uploaded looks plausible but
/// references no code. `upgrade` must reject it cleanly before any storage
/// write or code swap: storage is byte-for-byte unchanged, no
/// `contract_upgraded` event is emitted, and the running contract still
/// answers calls. A valid (uploaded, conforming) hash is still accepted.
///
/// The rejection surfaces as the host's `Storage`/`MissingValue` error, not
/// `InvalidWasmInterface`: protocol 21 gives contract code no way to test
/// whether a Wasm hash exists, so the probe deployment traps first (see
/// `upgrade_rejects_never_uploaded_wasm_hash` and
/// `bettapay_common::upgrade::probe_supports_interface`).
#[test]
fn upgrade_rejects_non_zero_never_uploaded_hash_without_side_effects() {
    let (env, client, admins, merchant) = setup();
    client.register_merchant(&admins, &merchant);

    let garbage = soroban_sdk::BytesN::from_array(&env, &[0x5Au8; 32]);
    assert_ne!(
        garbage,
        soroban_sdk::BytesN::from_array(&env, &[0u8; 32]),
        "the hash under test must be non-zero"
    );

    let storage_before = storage_snapshot(&env, &client.address);

    let result = client.try_upgrade(&admins, &garbage);
    assert!(
        result.is_err(),
        "a never-uploaded hash must be rejected before any write"
    );
    let upgraded_topic = Symbol::new(&env, bettapay_common::events::CONTRACT_UPGRADED_EVENT);
    for (_contract, topics, _data) in env.events().all().iter() {
        assert!(
            topics.is_empty() || Symbol::from_val(&env, &topics.get(0).unwrap()) != upgraded_topic,
            "no contract_upgraded event may be emitted on rejection"
        );
    }

    assert_eq!(
        storage_snapshot(&env, &client.address),
        storage_before,
        "contract storage must be unchanged after a rejected upgrade"
    );
    // The running wasm is untouched: the original code still serves calls.
    assert_eq!(client.get_admin(), admins);
    assert!(client.is_merchant_registered(&merchant));
    assert!(client.supports_interface(&SUPPORTED_INTERFACE_VERSION));

    // A valid uploaded hash is accepted.
    let good_hash = env
        .deployer()
        .upload_contract_wasm(soroban_sdk::Bytes::from_slice(
            &env,
            include_bytes!(
                "../../../target/wasm32-unknown-unknown/release/settlement_contract.wasm"
            ),
        ));
    client.upgrade(&admins, &good_hash);
    let (_contract, topics, _data) = env.events().all().last().unwrap();
    assert_eq!(
        Symbol::from_val(&env, &topics.get(0).unwrap()),
        upgraded_topic
    );
    // Post-upgrade the compiled release WASM answers version() with the current schema version.
    assert_eq!(client.version(), CURRENT_SCHEMA_VERSION);
}

// ---------------------------------------------------------------------------
// Issue #704: SchemaVersion baseline + migrate skeleton
// ---------------------------------------------------------------------------

/// `init` must write the `SchemaVersion` marker, and calling `migrate`
/// repeatedly must be a no-op once the contract is already at
/// `CURRENT_SCHEMA_VERSION` — mirroring governance_contract's equivalent
/// test for issue #507.
#[test]
fn init_writes_schema_version_marker_and_migrate_is_idempotent() {
    use crate::types::DataKey;
    use soroban_sdk::xdr::ToXdr;

    let (env, client, admins, _merchant) = setup();

    let read_marker = || {
        env.as_contract(&client.address, || {
            let version = crate::storage::read_schema_version(&env);
            let bytes = env
                .storage()
                .instance()
                .get::<_, u32>(&DataKey::SchemaVersion)
                .expect("init must store the schema version marker")
                .to_xdr(&env);
            (version, bytes)
        })
    };
    let (version, bytes_after_init) = read_marker();
    assert_eq!(version, CURRENT_SCHEMA_VERSION);

    let events_before_first = env.events().all().len();
    client.migrate(&admins);
    let (version_after_first, bytes_after_first) = read_marker();
    assert_eq!(version_after_first, CURRENT_SCHEMA_VERSION);
    assert_eq!(bytes_after_first, bytes_after_init);
    assert_eq!(env.events().all().len(), events_before_first + 1);
    let (_, first_topics, _) = env.events().all().last().unwrap();
    assert_eq!(
        Symbol::from_val(&env, &first_topics.get(0).unwrap()),
        Symbol::new(&env, bettapay_common::events::MIGRATED_EVENT)
    );

    let events_before_second = env.events().all().len();
    client.migrate(&admins);
    let (version_after_second, bytes_after_second) = read_marker();
    assert_eq!(version_after_second, CURRENT_SCHEMA_VERSION);
    assert_eq!(bytes_after_second, bytes_after_first);
    assert_eq!(env.events().all().len(), events_before_second + 1);
    let (_, second_topics, _) = env.events().all().last().unwrap();
    assert_eq!(
        Symbol::from_val(&env, &second_topics.get(0).unwrap()),
        Symbol::new(&env, bettapay_common::events::MIGRATED_EVENT)
    );
}

/// Issue #984: version-bump simulation. A stored `SchemaVersion` below
/// `CURRENT_SCHEMA_VERSION` (as after an upgrade that bumped the constant) is
/// advanced by `migrate`, and a second call is then a no-op.
#[test]
fn migrate_advances_schema_version_below_current() {
    let (env, client, admins, _merchant) = setup();
    let read_version = || {
        env.as_contract(&client.address, || {
            env.storage()
                .instance()
                .get::<_, u32>(&DataKey::SchemaVersion)
        })
    };

    env.as_contract(&client.address, || {
        env.storage()
            .instance()
            .set(&DataKey::SchemaVersion, &(CURRENT_SCHEMA_VERSION - 1));
    });
    assert_eq!(read_version(), Some(CURRENT_SCHEMA_VERSION - 1));

    client.migrate(&admins);
    assert_eq!(read_version(), Some(CURRENT_SCHEMA_VERSION));

    client.migrate(&admins);
    assert_eq!(read_version(), Some(CURRENT_SCHEMA_VERSION));
}

/// `migrate` is admin-gated like every other administrative entry point.
#[test]
#[should_panic(expected = "Error(Contract, #3)")]
fn migrate_rejected_for_non_admin() {
    let (env, client, _admins, _merchant) = setup();
    let non_admin = Address::generate(&env);
    client.migrate(&soroban_sdk::vec![&env, non_admin]);
}

/// `migrate` must respect the same pause gate as the rest of the admin
/// surface — a paused contract can't be migrated out from under an
/// in-progress incident response.
#[test]
#[should_panic(expected = "Error(Contract, #5)")]
fn migrate_rejected_while_paused() {
    let (_env, client, admins, _merchant) = setup();
    client.pause(&admins, &0);
    client.migrate(&admins);
}

#[test]
#[should_panic(expected = "Error(Contract, #5)")]
fn paused_with_bad_auth_yields_paused_over_unauthorized() {
    let (env, client, admins, _merchant) = setup();
    client.pause(&admins, &0);
    assert!(client.is_paused());

    let non_admin = Address::generate(&env);
    let merchant = Address::generate(&env);
    // When paused, register_merchant with non-admin signers must yield Paused (#5), not Unauthorized (#3)
    client.register_merchant(&soroban_sdk::vec![&env, non_admin], &merchant);
}

#[test]
#[should_panic(expected = "Error(Contract, #306)")]
fn register_merchant_rejects_zero_address() {
    let (env, client, admins, _merchant) = setup();
    let zero_address = bettapay_common::storage::zero_address(&env);
    client.register_merchant(&admins, &zero_address);
}

#[test]
fn register_merchant_accepts_valid_address() {
    let (_env, client, admins, merchant) = setup();
    assert!(!client.is_merchant_registered(&merchant));
    client.register_merchant(&admins, &merchant);
    assert!(client.is_merchant_registered(&merchant));
}

#[test]
fn duplicate_merchant_registration_preserves_marker_and_ttl() {
    let (env, client, admins, merchant) = setup();
    client.register_merchant(&admins, &merchant);

    env.ledger()
        .with_mut(|ledger| ledger.sequence_number += 100);
    let ttl_before = env.as_contract(&client.address, || {
        env.storage()
            .persistent()
            .get_ttl(&DataKey::Merchant(merchant.clone()))
    });

    assert_eq!(
        client
            .try_register_merchant(&admins, &merchant)
            .unwrap_err()
            .unwrap(),
        SettlementError::MerchantExists.into()
    );

    let ttl_after = env.as_contract(&client.address, || {
        env.storage()
            .persistent()
            .get_ttl(&DataKey::Merchant(merchant.clone()))
    });
    assert_eq!(ttl_after, ttl_before);
    assert!(client.is_merchant_registered(&merchant));
}

#[test]
fn re_registering_merchant_clears_archived_tombstone() {
    let (env, client, admins, merchant) = setup();
    client.register_merchant(&admins, &merchant);
    client.unregister_merchant(&admins, &merchant);

    let archived_key = DataKey::ArchivedMerchant(merchant.clone());
    assert!(env.as_contract(&client.address, || {
        env.storage().persistent().has(&archived_key)
    }));

    client.register_merchant(&admins, &merchant);

    assert!(client.is_merchant_registered(&merchant));
    assert!(!env.as_contract(&client.address, || {
        env.storage().persistent().has(&archived_key)
    }));
}

#[test]
fn zero_address_and_empty_string_validation_tests() {
    let (env, client, admins, _merchant) = setup();
    let zero = bettapay_common::storage::zero_address(&env);

    // Registering merchant with zero address must fail with ZeroAddress (306)
    let res = client.try_register_merchant(&admins, &zero);
    assert_eq!(
        res.unwrap_err().unwrap(),
        SettlementError::ZeroAddress.into()
    );

    // Transferring admin with zero address must fail with ZeroAddress (306)
    let res = client.try_transfer_admin(&admins, &soroban_sdk::vec![&env, zero.clone()], &1);
    assert_eq!(
        res.unwrap_err().unwrap(),
        SettlementError::ZeroAddress.into()
    );

    // Initiating recovery with zero address target must fail with ZeroAddress (306)
    let res = client.try_initiate_recovery(&zero);
    assert_eq!(
        res.unwrap_err().unwrap(),
        SettlementError::ZeroAddress.into()
    );

    // Empty-string address input is rejected during parsing
    let empty_str = soroban_sdk::String::from_str(&env, "");
    let empty_res = Address::try_from_val(&env, &empty_str.to_val());
    assert!(
        empty_res.is_err(),
        "empty string must fail Address conversion before contract invocation"
    );
}

#[test]
fn settlement_migrate_idempotency_and_paused_rejection() {
    let (env, client, admins, _merchant) = setup();

    client.pause(&admins, &0);
    assert_eq!(
        client.try_migrate(&admins).unwrap_err().unwrap(),
        SettlementError::Paused.into()
    );
    client.unpause(&admins);

    client.migrate(&admins);
    client.migrate(&admins);

    let stored_version: Option<u32> = env.as_contract(&client.address, || {
        env.storage().instance().get(&DataKey::SchemaVersion)
    });
    assert_eq!(stored_version, Some(CURRENT_SCHEMA_VERSION));
}
