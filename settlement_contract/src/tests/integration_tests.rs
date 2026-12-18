//! Cross-contract lifecycle integration tests.
//!
//! These tests exercise the full end-to-end interaction between the
//! `governance_contract` and `settlement_contract` deployed side-by-side in
//! the same Soroban test environment. The goal is to verify the cross-contract
//! interface (fee-config propagation, governance-address validation, fee
//! ceiling enforcement, coordinated admin operations, etc.) rather than each
//! contract in isolation — that coverage is already provided by the unit-test
//! suites in `admin_tests.rs` and the governance crate's own modules.

use crate::*;
use proptest::prelude::*;
use soroban_sdk::testutils::storage::Persistent;
use soroban_sdk::testutils::{Address as _, Events, Ledger};
use soroban_sdk::{Address, BytesN, Env, FromVal, Symbol, TryFromVal, Vec};

use bettapay_common::constants::{BPS_DENOMINATOR, RECOVERY_DELAY_SECONDS};
use bettapay_common::events::AdminTransferred;

use governance_contract::{
    FeeConfig as GovFeeConfig, GovernanceContract, GovernanceContractClient,
};

/// Deploys a *real* `GovernanceContract` and initializes it with the supplied
/// admin set. Returns the test environment plus the governance client and the
/// admin vector for convenience.
#[allow(dead_code)]
pub fn setup_governance() -> (
    Env,
    GovernanceContractClient<'static>,
    Vec<Address>,
    Address,
) {
    let env = Env::default();
    env.mock_all_auths();

    let admin = Address::generate(&env);
    let recovery_address = Address::generate(&env);
    let contract_id = env.register_contract(None, GovernanceContract);
    let client = GovernanceContractClient::new(&env, &contract_id);
    let admins = soroban_sdk::vec![&env, admin];
    let deployer = Address::generate(&env);
    client.init(&deployer, &admins, &1, &recovery_address);
    (env, client, admins, recovery_address)
}

/// Deploys both contracts in the same `Env`, initializes governance, and
/// wires settlement's governance pointer to the real instance.
///
/// Returns: `(env, gov_client, gov_admins, settlement_client, settlement_admins, merchant)`
pub fn setup_both() -> (
    Env,
    GovernanceContractClient<'static>,
    Vec<Address>,
    SettlementContractClient<'static>,
    Vec<Address>,
    Address,
) {
    let env = Env::default();
    env.mock_all_auths();

    let gov_admin = Address::generate(&env);
    let gov_recovery = Address::generate(&env);
    let gov_admins = soroban_sdk::vec![&env, gov_admin.clone()];
    let gov_id = env.register_contract(None, GovernanceContract);
    let gov_client = GovernanceContractClient::new(&env, &gov_id);
    let deployer = Address::generate(&env);
    gov_client.init(&deployer, &gov_admins, &1, &gov_recovery);

    let settle_admin = Address::generate(&env);
    let settle_recovery = Address::generate(&env);
    let settle_admins = soroban_sdk::vec![&env, settle_admin.clone()];
    let merchant = Address::generate(&env);
    let settle_id = env.register_contract(None, SettlementContract);
    let settle_client = SettlementContractClient::new(&env, &settle_id);
    let deployer = Address::generate(&env);
    settle_client.init(&deployer, &settle_admins, &1, &gov_id, &settle_recovery);

    (
        env,
        gov_client,
        gov_admins,
        settle_client,
        settle_admins,
        merchant,
    )
}

// ---------------------------------------------------------------------------
// Initialization & cross-contract wiring
// ---------------------------------------------------------------------------

#[test]
fn settlement_init_accepts_real_governance_address() {
    let (env, gov_client, gov_admins, settle_client, settle_admins, _merchant) = setup_both();

    assert!(gov_client.is_initialized());
    assert!(settle_client.is_initialized());
    assert_eq!(settle_client.get_admin(), settle_admins);
    assert_eq!(settle_client.get_governance(), gov_client.address);
    assert_eq!(gov_client.get_admin(), gov_admins);
    let _ = env;
}

#[test]
fn settlement_falls_back_to_bootstrap_without_governance_fee_config() {
    let (_env, _gov_client, _gov_admins, settle_client, settle_admins, merchant) = setup_both();
    settle_client.register_merchant(&settle_admins, &merchant);

    let split = settle_client.calculate_fee_split(&merchant, &10_000);
    // Bootstrap default is 100 bps platform, 5 network — fee = 105, merchant = 9895.
    assert_eq!(split.platform_fee_amount, 100);
    assert_eq!(split.network_fee_amount, 5);
    assert_eq!(split.merchant_payout_amount, 9_895);
}

// ---------------------------------------------------------------------------
// Governance fee-config propagation to settlement
// ---------------------------------------------------------------------------

#[test]
fn governance_fee_config_propagates_via_effective_settlement_rule() {
    let (env, gov_client, gov_admins, settle_client, settle_admins, merchant) = setup_both();

    settle_client.register_merchant(&settle_admins, &merchant);

    let cfg = GovFeeConfig {
        platform_fee_bps: 250,
        network_fee_bps: 50,
    };
    gov_client.set_fee_config(&gov_admins, &cfg);

    let split = settle_client.calculate_fee_split(&merchant, &10_000);
    assert_eq!(split.platform_fee_amount, 250, "250 bps of 10_000");
    assert_eq!(split.network_fee_amount, 50, "50 bps of 10_000");
    assert_eq!(split.merchant_payout_amount, 9_700);

    let stored = gov_client.get_fee_config().unwrap();
    assert_eq!(stored.platform_fee_bps, 250);
    assert_eq!(stored.network_fee_bps, 50);
    let _ = env;
}

#[test]
fn governance_fee_config_acts_as_ceiling_for_merchant_rules() {
    let (env, gov_client, gov_admins, settle_client, settle_admins, merchant) = setup_both();
    settle_client.register_merchant(&settle_admins, &merchant);

    gov_client.set_fee_config(
        &gov_admins,
        &GovFeeConfig {
            platform_fee_bps: 500,
            network_fee_bps: 500,
        },
    );

    let ok_rule = SettlementRule {
        platform_fee_bps: 400,
        network_fee_bps: 400,
        settlement_delay_ledger: 10,
        auto_settle: false,
    };
    settle_client.set_settlement_rule(&settle_admins, &merchant, &ok_rule);

    let bad_rule = SettlementRule {
        platform_fee_bps: 600,
        network_fee_bps: 100,
        settlement_delay_ledger: 0,
        auto_settle: false,
    };
    let result = settle_client.try_set_settlement_rule(&settle_admins, &merchant, &bad_rule);
    assert!(
        result.is_err(),
        "rule exceeding governance ceiling must panic"
    );

    let _ = env;
}

#[test]
fn global_default_rule_respects_governance_fee_ceiling() {
    let (env, gov_client, gov_admins, settle_client, settle_admins, _merchant) = setup_both();

    gov_client.set_fee_config(
        &gov_admins,
        &GovFeeConfig {
            platform_fee_bps: 200,
            network_fee_bps: 100,
        },
    );

    let ok_default = SettlementRule {
        platform_fee_bps: 150,
        network_fee_bps: 80,
        settlement_delay_ledger: 5,
        auto_settle: true,
    };
    settle_client.set_default_rule(&settle_admins, &ok_default);

    let bad_default = SettlementRule {
        platform_fee_bps: 300,
        network_fee_bps: 50,
        settlement_delay_ledger: 5,
        auto_settle: true,
    };
    let result = settle_client.try_set_default_rule(&settle_admins, &bad_default);
    assert!(
        result.is_err(),
        "default exceeding governance ceiling must panic"
    );

    let _ = env;
}

#[test]
fn scheduled_merchant_rule_rejects_governance_ceiling_at_execution() {
    let (env, gov_client, gov_admins, settle_client, settle_admins, merchant) = setup_both();
    settle_client.register_merchant(&settle_admins, &merchant);
    gov_client.set_fee_config(
        &gov_admins,
        &GovFeeConfig {
            platform_fee_bps: 500,
            network_fee_bps: 500,
        },
    );

    let rule = SettlementRule {
        platform_fee_bps: 600,
        network_fee_bps: 100,
        settlement_delay_ledger: 0,
        auto_settle: false,
    };
    let operation = Operation::SetSettlementRule(merchant.clone(), rule);
    settle_client.schedule(&settle_admins, &operation, &DEFAULT_TIMELOCK_DELAY_SECONDS);
    env.ledger()
        .with_mut(|ledger| ledger.timestamp += DEFAULT_TIMELOCK_DELAY_SECONDS);

    assert!(settle_client
        .try_execute(&settle_admins.get(0).unwrap().clone(), &operation)
        .is_err());
    assert!(settle_client.get_settlement_rule(&merchant).is_none());
}

#[test]
fn scheduled_default_rule_rejects_governance_ceiling_at_execution() {
    let (env, gov_client, gov_admins, settle_client, settle_admins, _merchant) = setup_both();
    gov_client.set_fee_config(
        &gov_admins,
        &GovFeeConfig {
            platform_fee_bps: 200,
            network_fee_bps: 100,
        },
    );

    let rule = SettlementRule {
        platform_fee_bps: 300,
        network_fee_bps: 50,
        settlement_delay_ledger: 0,
        auto_settle: false,
    };
    let operation = Operation::SetDefaultRule(rule);
    settle_client.schedule(&settle_admins, &operation, &DEFAULT_TIMELOCK_DELAY_SECONDS);
    env.ledger()
        .with_mut(|ledger| ledger.timestamp += DEFAULT_TIMELOCK_DELAY_SECONDS);

    assert!(settle_client
        .try_execute(&settle_admins.get(0).unwrap().clone(), &operation)
        .is_err());
    assert!(settle_client.get_default_rule().is_none());
}

#[test]
fn stored_payment_record_uses_propagated_governance_fees_when_no_explicit_rule() {
    let (env, gov_client, gov_admins, settle_client, settle_admins, merchant) = setup_both();
    settle_client.register_merchant(&settle_admins, &merchant);

    gov_client.set_fee_config(
        &gov_admins,
        &GovFeeConfig {
            platform_fee_bps: 200,
            network_fee_bps: 100,
        },
    );

    let payment_ref = BytesN::<32>::from_array(&env, &[7u8; 32]);
    let amount: i128 = 10_000;
    let split = settle_client.store_payment_reference(&merchant, &payment_ref, &amount);

    assert_eq!(split.platform_fee_amount, 200);
    assert_eq!(split.network_fee_amount, 100);
    assert_eq!(split.merchant_payout_amount, 9_700);

    let record = settle_client
        .get_payment_reference(&merchant, &payment_ref, &soroban_sdk::vec![&env])
        .expect("payment record must exist");
    assert_eq!(record.amount, amount);
    assert_eq!(record.platform_fee_amount, 200);
    assert_eq!(record.network_fee_amount, 100);
    assert_eq!(record.merchant_payout_amount, 9_700);
    assert_eq!(record.platform_fee_bps, 200);
    assert_eq!(record.network_fee_bps, 100);
}

// ---------------------------------------------------------------------------
// `update_governance` re-wires settlement to a new governance instance
// ---------------------------------------------------------------------------

#[test]
fn update_governance_switches_fee_source_to_new_instance() {
    let env = Env::default();
    env.mock_all_auths();

    let gov_admin = Address::generate(&env);
    let gov_recovery = Address::generate(&env);
    let gov_admins = soroban_sdk::vec![&env, gov_admin.clone()];

    let old_gov_id = env.register_contract(None, GovernanceContract);
    let old_gov = GovernanceContractClient::new(&env, &old_gov_id);
    let deployer = Address::generate(&env);
    old_gov.init(&deployer, &gov_admins, &1, &gov_recovery);
    old_gov.set_fee_config(
        &gov_admins,
        &GovFeeConfig {
            platform_fee_bps: 100,
            network_fee_bps: 20,
        },
    );

    let new_gov_id = env.register_contract(None, GovernanceContract);
    let new_gov = GovernanceContractClient::new(&env, &new_gov_id);
    let deployer = Address::generate(&env);
    new_gov.init(&deployer, &gov_admins, &1, &gov_recovery);
    new_gov.set_fee_config(
        &gov_admins,
        &GovFeeConfig {
            platform_fee_bps: 500,
            network_fee_bps: 50,
        },
    );

    let settle_admin = Address::generate(&env);
    let settle_recovery = Address::generate(&env);
    let settle_admins = soroban_sdk::vec![&env, settle_admin.clone()];
    let merchant = Address::generate(&env);
    let settle_id = env.register_contract(None, SettlementContract);
    let settle_client = SettlementContractClient::new(&env, &settle_id);
    let deployer = Address::generate(&env);
    settle_client.init(&deployer, &settle_admins, &1, &old_gov_id, &settle_recovery);
    settle_client.register_merchant(&settle_admins, &merchant);

    let before = settle_client.calculate_fee_split(&merchant, &10_000);
    assert_eq!(before.platform_fee_amount, 100);

    settle_client.update_governance(&settle_admins, &new_gov_id);

    let after = settle_client.calculate_fee_split(&merchant, &10_000);
    assert_eq!(
        after.platform_fee_amount, 500,
        "must use new governance BPS"
    );
    assert_eq!(after.network_fee_amount, 50, "must use new governance BPS");
}

// ---------------------------------------------------------------------------
// Pause coordination — each contract's pause flag is independent
// ---------------------------------------------------------------------------

#[test]
fn settlement_and_governance_pause_flags_are_independent() {
    let (_env, gov_client, gov_admins, settle_client, settle_admins, _merchant) = setup_both();

    assert!(!gov_client.is_paused());
    assert!(!settle_client.is_paused());

    settle_client.pause(&settle_admins, &0);
    assert!(settle_client.is_paused());
    assert!(!gov_client.is_paused());

    gov_client.pause(&gov_admins);
    assert!(gov_client.is_paused());
    assert!(settle_client.is_paused());

    settle_client.unpause(&settle_admins);
    assert!(!settle_client.is_paused());
    assert!(gov_client.is_paused());

    gov_client.unpause(&gov_admins);
    assert!(!gov_client.is_paused());
    assert!(!settle_client.is_paused());
}

#[test]
fn pausing_settlement_does_not_block_governance_writes_and_vice_versa() {
    let (env, gov_client, gov_admins, settle_client, settle_admins, merchant) = setup_both();
    settle_client.register_merchant(&settle_admins, &merchant);

    settle_client.pause(&settle_admins, &0);
    gov_client.set_fee_config(
        &gov_admins,
        &GovFeeConfig {
            platform_fee_bps: 300,
            network_fee_bps: 60,
        },
    );
    assert_eq!(gov_client.get_fee_config().unwrap().platform_fee_bps, 300);
    settle_client.unpause(&settle_admins);

    gov_client.pause(&gov_admins);
    let rule = SettlementRule {
        platform_fee_bps: 200,
        network_fee_bps: 40,
        settlement_delay_ledger: 0,
        auto_settle: false,
    };
    settle_client.set_default_rule(&settle_admins, &rule);
    let stored = settle_client.get_default_rule().unwrap();
    assert_eq!(stored.platform_fee_bps, 200);
    let _ = env;
}

// ---------------------------------------------------------------------------
// Recovery lifecycle — both contracts support the same recovery flow
// ---------------------------------------------------------------------------

#[test]
fn recovery_flows_execute_independently_on_both_contracts() {
    let (env, gov_client, _gov_admins, settle_client, _settle_admins, _merchant) = setup_both();

    let new_gov_admin = Address::generate(&env);
    let new_settle_admin = Address::generate(&env);

    gov_client.initiate_recovery(&new_gov_admin);
    settle_client.initiate_recovery(&new_settle_admin);

    env.ledger()
        .with_mut(|ledger| ledger.timestamp += RECOVERY_DELAY_SECONDS);

    gov_client.execute_recovery();
    settle_client.execute_recovery();

    assert_eq!(
        gov_client.get_admin(),
        soroban_sdk::vec![&env, new_gov_admin]
    );
    assert_eq!(
        settle_client.get_admin(),
        soroban_sdk::vec![&env, new_settle_admin]
    );
}

#[test]
fn recovery_events_follow_shared_convention_on_both_contracts() {
    let (env, gov_client, _gov_admins, settle_client, _settle_admins, _merchant) = setup_both();

    let new_gov = Address::generate(&env);
    let new_settle = Address::generate(&env);

    gov_client.initiate_recovery(&new_gov);
    settle_client.initiate_recovery(&new_settle);

    env.ledger()
        .with_mut(|ledger| ledger.timestamp += RECOVERY_DELAY_SECONDS);

    gov_client.execute_recovery();
    settle_client.execute_recovery();

    let events = env.events().all();
    let mut found_gov = false;
    let mut found_settle = false;
    for i in 0..events.len() {
        let (_contract, topics, data) = events.get(i).unwrap();
        if topics.is_empty() {
            continue;
        }
        let sym = Symbol::from_val(&env, &topics.get(0).unwrap());
        if sym != Symbol::new(&env, "recovery_executed") {
            continue;
        }
        if let Ok(payload) = AdminTransferred::try_from_val(&env, &data) {
            if payload.new_admins.contains(&new_gov) {
                found_gov = true;
            }
            if payload.new_admins.contains(&new_settle) {
                found_settle = true;
            }
        }
    }
    assert!(
        found_gov,
        "governance recovery_executed matches shared event shape"
    );
    assert!(
        found_settle,
        "settlement recovery_executed matches shared event shape"
    );
}

// ---------------------------------------------------------------------------
// Admin transfer across both contracts
// ---------------------------------------------------------------------------

#[test]
fn admin_transfer_is_independent_and_preserves_other_contracts_state() {
    let (env, gov_client, gov_admins, settle_client, settle_admins, merchant) = setup_both();
    settle_client.register_merchant(&settle_admins, &merchant);
    let rule = SettlementRule {
        platform_fee_bps: 150,
        network_fee_bps: 30,
        settlement_delay_ledger: 4,
        auto_settle: false,
    };
    settle_client.set_settlement_rule(&settle_admins, &merchant, &rule);

    let new_gov_admin = Address::generate(&env);
    gov_client.transfer_admin(
        &gov_admins,
        &soroban_sdk::vec![&env, new_gov_admin.clone()],
        &1,
    );
    assert_eq!(
        gov_client.get_admin(),
        soroban_sdk::vec![&env, new_gov_admin]
    );

    let new_settle_admin = Address::generate(&env);
    settle_client.transfer_admin(
        &settle_admins,
        &soroban_sdk::vec![&env, new_settle_admin.clone()],
        &1,
    );
    assert_eq!(
        settle_client.get_admin(),
        soroban_sdk::vec![&env, new_settle_admin]
    );

    let stored = settle_client.get_settlement_rule(&merchant).unwrap();
    assert_eq!(stored.platform_fee_bps, 150);
    assert_eq!(stored.network_fee_bps, 30);
    assert_eq!(stored.settlement_delay_ledger, 4);
}

// ---------------------------------------------------------------------------
// Governance anchors / system params do not interfere with settlement storage.
// ---------------------------------------------------------------------------

#[test]
fn governance_anchors_and_system_params_do_not_interfere_with_settlement() {
    let (env, gov_client, gov_admins, settle_client, settle_admins, merchant) = setup_both();
    settle_client.register_merchant(&settle_admins, &merchant);

    let asset = Address::generate(&env);
    let anchor = Address::generate(&env);
    gov_client.upsert_anchor(&gov_admins, &asset, &anchor);
    gov_client.update_system_param(&gov_admins, &Symbol::new(&env, "max_pay"), &5_000_000);

    assert_eq!(gov_client.get_anchor(&asset), Some(anchor));
    assert_eq!(
        gov_client.get_system_param(&Symbol::new(&env, "max_pay")),
        Some(5_000_000)
    );

    // Bootstrap defaults still apply on the settlement side.
    let split = settle_client.calculate_fee_split(&merchant, &10_000);
    assert_eq!(split.platform_fee_amount, 100);
}

// ---------------------------------------------------------------------------
// Multisig threshold operations work independently across both contracts.
// ---------------------------------------------------------------------------

#[test]
fn multisig_threshold_works_independently_on_both_contracts() {
    let env = Env::default();
    env.mock_all_auths();

    let a1 = Address::generate(&env);
    let a2 = Address::generate(&env);
    let a3 = Address::generate(&env);
    let gov_recovery = Address::generate(&env);
    let settle_recovery = Address::generate(&env);

    let gov_admins = soroban_sdk::vec![&env, a1.clone(), a2.clone(), a3.clone()];
    let gov_id = env.register_contract(None, GovernanceContract);
    let gov_client = GovernanceContractClient::new(&env, &gov_id);
    let deployer = Address::generate(&env);
    gov_client.init(&deployer, &gov_admins, &2, &gov_recovery);

    let settle_admins = soroban_sdk::vec![&env, a1.clone(), a2.clone(), a3.clone()];
    let settle_id = env.register_contract(None, SettlementContract);
    let settle_client = SettlementContractClient::new(&env, &settle_id);
    let deployer = Address::generate(&env);
    settle_client.init(&deployer, &settle_admins, &2, &gov_id, &settle_recovery);

    let one_signer = soroban_sdk::vec![&env, a1.clone()];
    let three_signers = soroban_sdk::vec![&env, a1.clone(), a2.clone(), a3.clone()];

    let result_gov = gov_client.try_update_system_param(&one_signer, &Symbol::new(&env, "k"), &1);
    assert!(
        result_gov.is_err(),
        "governance rejects sub-threshold signers"
    );

    let result_settle = settle_client.try_pause(&one_signer, &0);
    assert!(
        result_settle.is_err(),
        "settlement rejects sub-threshold signers"
    );

    // change_threshold requires threshold + 1 = 3 signers.
    gov_client.change_threshold(&three_signers, &3);
    assert_eq!(gov_client.get_threshold(), 3);

    settle_client.change_threshold(&three_signers, &3);
    assert_eq!(settle_client.get_threshold(), 3);
}

// ---------------------------------------------------------------------------
// Full end-to-end lifecycle: configure governance, register merchant,
// set rules, store payments, verify splits, batch-read records.
// ---------------------------------------------------------------------------

#[test]
fn full_lifecycle_configure_governance_then_process_payments() {
    let (env, gov_client, gov_admins, settle_client, settle_admins, merchant) = setup_both();

    // 1. Governance publishes protocol-wide fee config and anchor list.
    gov_client.set_fee_config(
        &gov_admins,
        &GovFeeConfig {
            platform_fee_bps: 250,
            network_fee_bps: 50,
        },
    );
    let usdc = Address::generate(&env);
    let usdc_anchor = Address::generate(&env);
    gov_client.upsert_anchor(&gov_admins, &usdc, &usdc_anchor);

    // 2. Settlement admin tightens the global default rule (below ceiling).
    let global_default = SettlementRule {
        platform_fee_bps: 200,
        network_fee_bps: 30,
        settlement_delay_ledger: 50,
        auto_settle: true,
    };
    settle_client.set_default_rule(&settle_admins, &global_default);

    // 3. Register a merchant and assign them a custom rule.
    settle_client.register_merchant(&settle_admins, &merchant);
    let merchant_rule = SettlementRule {
        platform_fee_bps: 150,
        network_fee_bps: 20,
        settlement_delay_ledger: 20,
        auto_settle: false,
    };
    settle_client.set_settlement_rule(&settle_admins, &merchant, &merchant_rule);

    // 4. Store several payment references.
    let r1 = BytesN::<32>::from_array(&env, &[1u8; 32]);
    let r2 = BytesN::<32>::from_array(&env, &[2u8; 32]);
    let r3 = BytesN::<32>::from_array(&env, &[3u8; 32]);
    let r4 = BytesN::<32>::from_array(&env, &[4u8; 32]);
    let mut refs = Vec::new(&env);
    refs.push_back(r1.clone());
    refs.push_back(r2.clone());
    refs.push_back(r3.clone());
    refs.push_back(r4.clone());
    let amounts: [i128; 4] = [100_000, 250_000, 50_000, 1_234_567];
    settle_client.store_payment_reference(&merchant, &r1, &amounts[0]);
    settle_client.store_payment_reference(&merchant, &r2, &amounts[1]);
    settle_client.store_payment_reference(&merchant, &r3, &amounts[2]);
    settle_client.store_payment_reference(&merchant, &r4, &amounts[3]);

    // 5. Verify each payment locked in the custom rule BPS & correct ceil-rounding splits.
    let check = |idx: u32, r: BytesN<32>, a: i128| {
        let rec = settle_client
            .get_payment_reference(&merchant, &r, &soroban_sdk::vec![&env])
            .unwrap();
        assert_eq!(
            rec.platform_fee_bps, 150,
            "payment {idx} uses merchant rule BPS"
        );
        assert_eq!(
            rec.network_fee_bps, 20,
            "payment {idx} uses merchant rule BPS"
        );
        assert_eq!(rec.settlement_delay_ledger, 20);
        assert!(!rec.auto_settle);
        let platform = (a * 150 + 9_999) / 10_000;
        let network = (a * 20 + 9_999) / 10_000;
        let merchant_net = a - platform - network;
        assert_eq!(
            rec.platform_fee_amount, platform,
            "payment {idx} platform fee"
        );
        assert_eq!(rec.network_fee_amount, network, "payment {idx} network fee");
        assert_eq!(
            rec.merchant_payout_amount, merchant_net,
            "payment {idx} merchant net"
        );
    };
    check(0, r1, amounts[0]);
    check(1, r2, amounts[1]);
    check(2, r3, amounts[2]);
    check(3, r4, amounts[3]);

    // 6. Governance anchor and fee config remain independently retrievable.
    assert_eq!(gov_client.get_anchor(&usdc), Some(usdc_anchor));
    let stored_fees = gov_client.get_fee_config().unwrap();
    assert_eq!(stored_fees.platform_fee_bps, 250);
    assert_eq!(stored_fees.network_fee_bps, 50);

    // 7. Batch-read returns consistent ordering & length.
    let records = settle_client.get_payments(&merchant, &refs, &0, &soroban_sdk::vec![&env]);
    assert_eq!(records.records.len(), 4);
    for i in 0..amounts.len() as u32 {
        assert_eq!(records.records.get(i).unwrap().amount, amounts[i as usize]);
    }
}

// ---------------------------------------------------------------------------
// `MIN_PAYMENT_AMOUNT` floor — see the constant's doc comment for the rationale.
// ---------------------------------------------------------------------------

/// Locks the derivation `MIN_PAYMENT_AMOUNT == BPS_DENOMINATOR / 100`, so that
/// changing either value without revisiting the ceil-rounding argument breaks
/// the build rather than silently widening the fee distortion.
#[test]
fn min_payment_amount_is_derived_from_bps_denominator() {
    assert_eq!(MIN_PAYMENT_AMOUNT, 100);
    assert_eq!(MIN_PAYMENT_AMOUNT, (BPS_DENOMINATOR / 100) as i128);
}

#[test]
#[should_panic(expected = "Error(Contract, #313)")]
fn store_payment_reference_rejects_amount_below_min() {
    let (env, _gov_client, _gov_admins, settle_client, settle_admins, merchant) = setup_both();
    settle_client.register_merchant(&settle_admins, &merchant);

    let reference = BytesN::<32>::from_array(&env, &[9u8; 32]);
    settle_client.store_payment_reference(&merchant, &reference, &(MIN_PAYMENT_AMOUNT - 1));
}

#[test]
fn store_payment_reference_accepts_amount_at_min() {
    let (env, _gov_client, _gov_admins, settle_client, settle_admins, merchant) = setup_both();
    settle_client.register_merchant(&settle_admins, &merchant);

    let reference = BytesN::<32>::from_array(&env, &[10u8; 32]);
    let split = settle_client.store_payment_reference(&merchant, &reference, &MIN_PAYMENT_AMOUNT);

    assert_eq!(split.gross_amount, MIN_PAYMENT_AMOUNT);
    assert_eq!(
        split.platform_fee_amount + split.network_fee_amount + split.merchant_payout_amount,
        split.gross_amount,
        "fee legs plus merchant amount must reconstruct the gross amount"
    );
    // Bootstrap default rule applies (100 bps platform, 5 network): at the floor
    // each fee leg rounds up to 1 unit.
    assert_eq!(split.platform_fee_amount, 1);
    assert_eq!(split.network_fee_amount, 1);
    assert_eq!(split.merchant_payout_amount, 98);
}

// ---------------------------------------------------------------------------
// Issue 494: Normalized Error Tests
// ---------------------------------------------------------------------------

proptest! {
    #[test]
    fn public_calculate_fee_split_matches_ceil_invariant(
        amount in MIN_PAYMENT_AMOUNT..=1_000_000_000i128,
        (platform_fee_bps, network_fee_bps) in
            (5u32..=5_000, 5u32..=5_000)
                .prop_filter("fee sum must fit the denominator", |(platform, network)| {
                    *platform + *network <= BPS_DENOMINATOR
                }),
    ) {
        let (env, _gov_client, gov_admins, settle_client, settle_admins, merchant) = setup_both();
        settle_client.register_merchant(&settle_admins, &merchant);
        let rule = SettlementRule {
            platform_fee_bps,
            network_fee_bps,
            settlement_delay_ledger: 0,
            auto_settle: false,
        };
        settle_client.set_default_rule(&settle_admins, &rule);

        let split = settle_client.calculate_fee_split(&merchant, &amount);
        let denom = BPS_DENOMINATOR as i128;
        let platform = (amount * platform_fee_bps as i128 + denom - 1) / denom;
        let network = (amount * network_fee_bps as i128 + denom - 1) / denom;

        prop_assert_eq!(split.gross_amount, amount);
        prop_assert_eq!(split.platform_fee_amount, platform);
        prop_assert_eq!(split.network_fee_amount, network);
        prop_assert_eq!(split.merchant_payout_amount, (amount - platform - network).max(0));
        let _ = (env, gov_admins);
    }
}

#[test]
#[should_panic(expected = "Error(Contract, #313)")]
fn calculate_fee_split_rejects_amount_zero() {
    let (_env, _gov, _gov_admins, settle_client, settle_admins, merchant) = setup_both();
    settle_client.register_merchant(&settle_admins, &merchant);
    settle_client.calculate_fee_split(&merchant, &0);
}

#[test]
#[should_panic(expected = "Error(Contract, #313)")]
fn calculate_fee_split_rejects_amount_negative() {
    let (_env, _gov, _gov_admins, settle_client, settle_admins, merchant) = setup_both();
    settle_client.register_merchant(&settle_admins, &merchant);
    settle_client.calculate_fee_split(&merchant, &-10);
}

#[test]
#[should_panic(expected = "Error(Contract, #313)")]
fn calculate_fee_split_rejects_amount_below_min() {
    let (_env, _gov, _gov_admins, settle_client, settle_admins, merchant) = setup_both();
    settle_client.register_merchant(&settle_admins, &merchant);
    settle_client.calculate_fee_split(&merchant, &(MIN_PAYMENT_AMOUNT - 1));
}

// ---------------------------------------------------------------------------
// Issue 493: Payment references are scoped per merchant
// ---------------------------------------------------------------------------

/// The same 32-byte reference must be usable by two different merchants:
/// uniqueness is scoped to `(merchant, reference)`, so one merchant can no
/// longer squat on a reference to block another merchant (cross-merchant DoS).
/// Each record must also carry its own merchant attribution.
#[test]
fn cross_merchant_reference_reuse_is_allowed() {
    let (env, _gov_client, _gov_admins, settle_client, settle_admins, merchant) = setup_both();
    let merchant2 = Address::generate(&env);

    settle_client.register_merchant(&settle_admins, &merchant);
    settle_client.register_merchant(&settle_admins, &merchant2);

    let reference = BytesN::<32>::from_array(&env, &[7u8; 32]);

    // Merchant A stores the reference first.
    settle_client.store_payment_reference(&merchant, &reference, &1_000);
    // Merchant B is free to use the very same reference — no squatting.
    settle_client.store_payment_reference(&merchant2, &reference, &2_000);

    // Reads are scoped to the merchant namespace and records carry ownership.
    let rec_a = settle_client
        .get_payment_reference(&merchant, &reference, &soroban_sdk::vec![&env])
        .unwrap();
    let rec_b = settle_client
        .get_payment_reference(&merchant2, &reference, &soroban_sdk::vec![&env])
        .unwrap();

    assert_eq!(
        rec_a.merchant, merchant,
        "record A must attribute merchant A"
    );
    assert_eq!(
        rec_b.merchant, merchant2,
        "record B must attribute merchant B"
    );
    assert_eq!(rec_a.amount, 1_000);
    assert_eq!(rec_b.amount, 2_000);

    // Batch reads are scoped identically: merchant A only sees its own record.
    let refs = soroban_sdk::vec![&env, reference.clone()];
    let batch_a = settle_client.get_payments(&merchant, &refs, &0, &soroban_sdk::vec![&env]);
    assert_eq!(batch_a.records.len(), 1);
    assert_eq!(batch_a.records.get(0).unwrap().merchant, merchant);
    assert_eq!(batch_a.records.get(0).unwrap().amount, 1_000);
}

/// Within a single merchant, the reference stays unique: storing the same
/// reference twice for the same merchant must still be rejected.
#[test]
#[should_panic(expected = "Error(Contract, #303)")]
fn same_merchant_duplicate_reference_is_rejected() {
    let (env, _gov_client, _gov_admins, settle_client, settle_admins, merchant) = setup_both();
    settle_client.register_merchant(&settle_admins, &merchant);

    let reference = BytesN::<32>::from_array(&env, &[8u8; 32]);
    settle_client.store_payment_reference(&merchant, &reference, &1_000);
    // Same merchant + same reference -> duplicate.
    settle_client.store_payment_reference(&merchant, &reference, &2_000);
}

// ---------------------------------------------------------------------------
// Issue 714: Payment-record reads reject unauthorized callers
// ---------------------------------------------------------------------------

#[test]
fn stranger_cannot_read_payment_records_or_bump_ttl() {
    use crate::types::DataKey;

    let (env, _gov_client, _gov_admins, settle_client, settle_admins, merchant) = setup_both();
    let stranger = Address::generate(&env);
    settle_client.register_merchant(&settle_admins, &merchant);
    settle_client.register_merchant(&settle_admins, &stranger);

    let reference = BytesN::<32>::from_array(&env, &[21u8; 32]);
    settle_client.store_payment_reference(&merchant, &reference, &1_000);
    let payment_key = DataKey::Payment(merchant.clone(), reference.clone());

    env.ledger().with_mut(|ledger| {
        ledger.sequence_number += PAYMENT_TTL_BUMP - PAYMENT_TTL_THRESHOLD + 1;
    });
    let ttl_before = env.as_contract(&settle_client.address, || {
        env.storage().persistent().get_ttl(&payment_key)
    });

    // Disable mocked authorization so the merchant ownership check is real.
    env.set_auths(&[]);
    let single =
        settle_client.try_get_payment_reference(&merchant, &reference, &soroban_sdk::vec![&env]);
    assert!(
        single.is_err(),
        "a stranger must not read another merchant's payment"
    );

    let refs = soroban_sdk::vec![&env, reference.clone()];
    let batch = settle_client.try_get_payments(&merchant, &refs, &0, &soroban_sdk::vec![&env]);
    assert!(
        batch.is_err(),
        "a stranger must not read another merchant's payments"
    );

    let ttl_after = env.as_contract(&settle_client.address, || {
        env.storage().persistent().get_ttl(&payment_key)
    });
    assert_eq!(
        ttl_after, ttl_before,
        "unauthorized reads must not bump TTL"
    );

    // A stranger explicitly presented as an admin is rejected with Unauthorized.
    let invalid_admins = soroban_sdk::vec![&env, stranger];
    assert!(
        matches!(
            settle_client.try_get_payment_reference(&merchant, &reference, &invalid_admins),
            Err(Ok(e)) if e == soroban_sdk::Error::from_contract_error(
                SettlementError::Unauthorized as u32
            )
        ),
        "a non-admin signer must be rejected with Unauthorized"
    );

    // The same stranger-as-admin signer set is rejected with the identical
    // Unauthorized code on the batch read entry point (issue #981).
    assert!(
        matches!(
            settle_client.try_get_payments(&merchant, &refs, &0, &invalid_admins),
            Err(Ok(e)) if e == soroban_sdk::Error::from_contract_error(
                SettlementError::Unauthorized as u32
            )
        ),
        "a non-admin signer must be rejected with Unauthorized on get_payments"
    );
}

/// The merchant who owns the records can always read them back.
#[test]
fn get_payment_reference_owner_read_works() {
    let (env, _gov_client, _gov_admins, settle_client, settle_admins, merchant) = setup_both();
    settle_client.register_merchant(&settle_admins, &merchant);

    let reference = BytesN::<32>::from_array(&env, &[22u8; 32]);
    let split = settle_client.store_payment_reference(&merchant, &reference, &10_000);

    // The merchant's own read succeeds and returns the stored economics.
    let record = settle_client
        .get_payment_reference(&merchant, &reference, &soroban_sdk::vec![&env])
        .expect("owner read must succeed");
    assert_eq!(record.merchant, merchant);
    assert_eq!(record.amount, 10_000);
    assert_eq!(record.merchant_payout_amount, split.merchant_payout_amount);

    // Batch read for the owner works too.
    let missing_reference = BytesN::<32>::from_array(&env, &[23u8; 32]);
    let refs = soroban_sdk::vec![&env, reference, missing_reference];
    let records = settle_client.get_payments(&merchant, &refs, &0, &soroban_sdk::vec![&env]);
    assert_eq!(records.records.len(), 1);
    assert_eq!(records.records.get(0).unwrap().amount, 10_000);
}

// ---------------------------------------------------------------------------
// Issue 559: Payment-record reads enforce owner-or-admin auth
// ---------------------------------------------------------------------------

/// An admin can read any merchant's payment records through the same entry
/// points the merchant uses, by passing the admin signer set. This is the
/// admin half of the owner-or-admin read policy (issue #559).
#[test]
fn admin_reads_any_merchants_payment_records() {
    let (env, _gov_client, _gov_admins, settle_client, settle_admins, merchant) = setup_both();
    let merchant2 = Address::generate(&env);
    settle_client.register_merchant(&settle_admins, &merchant);
    settle_client.register_merchant(&settle_admins, &merchant2);

    let reference = BytesN::<32>::from_array(&env, &[41u8; 32]);
    settle_client.store_payment_reference(&merchant, &reference, &7_000);
    settle_client.store_payment_reference(&merchant2, &reference, &9_000);

    // Admin reads merchant A's single record with the admin signer set.
    let rec_a = settle_client
        .get_payment_reference(&merchant, &reference, &settle_admins)
        .unwrap();
    assert_eq!(rec_a.merchant, merchant);
    assert_eq!(rec_a.amount, 7_000);

    // And merchant B's record with the same signer set.
    let rec_b = settle_client
        .get_payment_reference(&merchant2, &reference, &settle_admins)
        .unwrap();
    assert_eq!(rec_b.merchant, merchant2);
    assert_eq!(rec_b.amount, 9_000);

    // The batch read works for the admin too.
    let refs = soroban_sdk::vec![&env, reference];
    let records = settle_client.get_payments(&merchant, &refs, &0, &settle_admins);
    assert_eq!(records.records.len(), 1);
    assert_eq!(records.records.get(0).unwrap().merchant, merchant);
    assert_eq!(records.records.get(0).unwrap().amount, 7_000);
}

// ---------------------------------------------------------------------------
// Issue 490: Unregistering a merchant orphans its payment records
// ---------------------------------------------------------------------------

/// A merchant's payment records must stop being readable once the merchant is
/// unregistered — no more post-unregister queries against records that are
/// only waiting out their TTL.
#[test]
fn payments_of_unregistered_merchant_are_orphaned() {
    let (env, _gov_client, _gov_admins, settle_client, settle_admins, merchant) = setup_both();
    settle_client.register_merchant(&settle_admins, &merchant);

    let reference = BytesN::<32>::from_array(&env, &[31u8; 32]);
    settle_client.store_payment_reference(&merchant, &reference, &1_000);

    // While registered, the merchant can read its own record.
    assert!(
        settle_client
            .get_payment_reference(&merchant, &reference, &soroban_sdk::vec![&env])
            .is_some(),
        "registered merchant must be able to read its own payment"
    );

    settle_client.unregister_merchant(&settle_admins, &merchant);
    assert!(!settle_client.is_merchant_registered(&merchant));

    // Post-unregister reads are rejected with PaymentOrphaned (#315).
    let orphaned = soroban_sdk::Error::from_contract_error(SettlementError::PaymentOrphaned as u32);
    let single =
        settle_client.try_get_payment_reference(&merchant, &reference, &soroban_sdk::vec![&env]);
    assert!(
        matches!(single, Err(Ok(ref err)) if *err == orphaned),
        "post-unregister single read must be rejected as orphaned"
    );

    let refs = soroban_sdk::vec![&env, reference];
    let batch = settle_client.try_get_payments(&merchant, &refs, &0, &soroban_sdk::vec![&env]);
    assert!(
        matches!(batch, Err(Ok(ref err)) if *err == orphaned),
        "post-unregister batch read must be rejected as orphaned"
    );
}

/// Orphaning lasts until the merchant re-registers: while unregistered the
/// `ArchivedMerchant` tombstone renders payment records unreadable (issue
/// #490), but re-registration clears the tombstone so the merchant can read
/// its records again (issue #685).
#[test]
fn re_registration_clears_orphan_tombstone() {
    let (env, _gov_client, _gov_admins, settle_client, settle_admins, merchant) = setup_both();
    settle_client.register_merchant(&settle_admins, &merchant);

    let reference = BytesN::<32>::from_array(&env, &[32u8; 32]);
    settle_client.store_payment_reference(&merchant, &reference, &1_000);

    settle_client.unregister_merchant(&settle_admins, &merchant);
    assert!(!settle_client.is_merchant_registered(&merchant));

    // While unregistered, reads are rejected with PaymentOrphaned (#315).
    let orphaned = soroban_sdk::Error::from_contract_error(SettlementError::PaymentOrphaned as u32);
    // The tombstone outlives the registration cycle.
    let result =
        settle_client.try_get_payment_reference(&merchant, &reference, &soroban_sdk::vec![&env]);
    assert!(
        matches!(result, Err(Ok(ref err)) if *err == orphaned),
        "while unregistered the merchant's payments must be orphaned"
    );

    // Re-registration removes the tombstone (issue #685), restoring readability.
    settle_client.register_merchant(&settle_admins, &merchant);
    assert!(settle_client.is_merchant_registered(&merchant));
    assert!(
        settle_client
            .get_payment_reference(&merchant, &reference, &soroban_sdk::vec![&env])
            .is_some(),
        "re-registration must clear the tombstone and restore record readability"
    );
}

/// The timelocked unregister path (Operation::UnregisterMerchant executed
/// through the admin timelock) must orphan payments exactly like the direct
/// unregister_merchant entry point.
#[test]
fn timelocked_unregister_also_orphans_payments() {
    let (env, _gov_client, _gov_admins, settle_client, settle_admins, merchant) = setup_both();
    let admin = settle_admins.get(0).unwrap();
    settle_client.register_merchant(&settle_admins, &merchant);

    let reference = BytesN::<32>::from_array(&env, &[33u8; 32]);
    settle_client.store_payment_reference(&merchant, &reference, &1_000);

    let operation = Operation::UnregisterMerchant(merchant.clone());
    settle_client.schedule(
        &soroban_sdk::vec![&env, admin],
        &operation,
        &DEFAULT_TIMELOCK_DELAY_SECONDS,
    );
    env.ledger()
        .with_mut(|ledger| ledger.timestamp += DEFAULT_TIMELOCK_DELAY_SECONDS);
    settle_client.execute(&settle_admins.get(0).unwrap().clone(), &operation);

    assert!(!settle_client.is_merchant_registered(&merchant));
    let result =
        settle_client.try_get_payment_reference(&merchant, &reference, &soroban_sdk::vec![&env]);
    assert!(
        matches!(
            result,
            Err(Ok(ref err))
                if *err
                    == soroban_sdk::Error::from_contract_error(
                        SettlementError::PaymentOrphaned as u32
                    )
        ),
        "timelocked unregister must orphan payments too"
    );
}

// ---------------------------------------------------------------------------
// Issue 495: Reentrancy Guard
// ---------------------------------------------------------------------------

// A mock governance contract that attempts to reenter `store_payment_reference`
// during the `get_fee_config` call.
use soroban_sdk::{contract, contractimpl, IntoVal};

#[contract]
pub struct ReentrantGovernanceMock;

#[contractimpl]
impl ReentrantGovernanceMock {
    pub fn get_fee_config(env: Env) -> Option<GovFeeConfig> {
        // Attempt reentrancy if attack is armed
        if let Some(target_settle) = env
            .storage()
            .instance()
            .get::<_, Address>(&Symbol::new(&env, "target_settle"))
        {
            let settle_client = SettlementContractClient::new(&env, &target_settle);
            let merchant: Address = env
                .storage()
                .instance()
                .get(&Symbol::new(&env, "target_merchant"))
                .unwrap();
            let reference: BytesN<32> = env
                .storage()
                .instance()
                .get(&Symbol::new(&env, "target_ref"))
                .unwrap();

            // This should fail with DuplicatePaymentReference because the dummy record locks it
            let _ = settle_client.try_store_payment_reference(&merchant, &reference, &1000);
        }
        None
    }

    pub fn setup_attack(
        env: Env,
        target_settle: Address,
        target_merchant: Address,
        target_ref: BytesN<32>,
    ) {
        env.storage()
            .instance()
            .set(&Symbol::new(&env, "target_settle"), &target_settle);
        env.storage()
            .instance()
            .set(&Symbol::new(&env, "target_merchant"), &target_merchant);
        env.storage()
            .instance()
            .set(&Symbol::new(&env, "target_ref"), &target_ref);
    }
}

#[test]
fn store_payment_reference_prevents_reentrancy() {
    let env = Env::default();
    env.mock_all_auths();

    let settle_admin = Address::generate(&env);
    let settle_recovery = Address::generate(&env);
    let settle_admins = soroban_sdk::vec![&env, settle_admin.clone()];

    let mock_gov_id = env.register_contract(None, ReentrantGovernanceMock);
    let settle_id = env.register_contract(None, SettlementContract);

    let settle_client = SettlementContractClient::new(&env, &settle_id);
    let deployer = Address::generate(&env);
    settle_client.init(
        &deployer,
        &settle_admins,
        &1,
        &mock_gov_id,
        &settle_recovery,
    );

    let merchant = Address::generate(&env);
    settle_client.register_merchant(&settle_admins, &merchant);

    let reference = BytesN::<32>::from_array(&env, &[99u8; 32]);

    // Configure the malicious mock to reenter with the same reference
    env.invoke_contract::<()>(
        &mock_gov_id,
        &Symbol::new(&env, "setup_attack"),
        soroban_sdk::vec![
            &env,
            settle_id.into_val(&env),
            merchant.into_val(&env),
            reference.into_val(&env)
        ],
    );

    // This call triggers read_rule_or_default -> read_governance_fee_rule -> get_fee_config on our mock
    settle_client.store_payment_reference(&merchant, &reference, &1000);

    // Verify only one payment_stored event was emitted
    let events = env.events().all();
    let mut store_count = 0;
    for i in 0..events.len() {
        let (_contract, topics, _data) = events.get(i).unwrap();
        if !topics.is_empty() {
            let sym = Symbol::from_val(&env, &topics.get(0).unwrap());
            if sym == Symbol::new(&env, "payment_stored") {
                store_count += 1;
            }
        }
    }
    assert_eq!(
        store_count, 1,
        "payment_stored should be emitted exactly once"
    );
}

// ---------------------------------------------------------------------------
// Issue 496: Batch Lookup Caps
// ---------------------------------------------------------------------------

#[test]
#[should_panic(expected = "Error(Contract, #314)")]
fn get_payments_rejects_batch_too_large() {
    let (env, _gov, _gov_admins, settle_client, settle_admins, merchant) = setup_both();
    settle_client.register_merchant(&settle_admins, &merchant);

    let mut refs = Vec::new(&env);
    // Create MAX_PAYMENTS_BATCH + 1 elements
    for i in 0..101u8 {
        refs.push_back(BytesN::<32>::from_array(&env, &[i; 32]));
    }

    settle_client.get_payments(&merchant, &refs, &0, &soroban_sdk::vec![&env]);
}

#[test]
fn get_payments_accepts_max_batch_size() {
    let (env, _gov, _gov_admins, settle_client, settle_admins, merchant) = setup_both();
    settle_client.register_merchant(&settle_admins, &merchant);

    let mut refs = Vec::new(&env);
    for i in 0..100u8 {
        refs.push_back(BytesN::<32>::from_array(&env, &[i; 32]));
    }

    let payments = settle_client.get_payments(&merchant, &refs, &0, &soroban_sdk::vec![&env]);
    assert_eq!(payments.records.len(), 0); // No payments stored, but succeeds
    assert_eq!(
        payments.next_cursor,
        Some(100),
        "a full page (refs.len() == MAX_PAYMENTS_BATCH) must signal more may remain"
    );
}

/// A caller-supplied cursor near `u32::MAX` plus a full page must not trap on
/// arithmetic overflow; `next_cursor` saturates at `u32::MAX` instead.
#[test]
fn get_payments_cursor_near_u32_max_does_not_overflow() {
    let (env, _gov, _gov_admins, settle_client, settle_admins, merchant) = setup_both();
    settle_client.register_merchant(&settle_admins, &merchant);

    let mut refs = Vec::new(&env);
    for i in 0..MAX_PAYMENTS_BATCH {
        refs.push_back(BytesN::<32>::from_array(&env, &[i as u8; 32]));
    }

    let page = settle_client.get_payments(&merchant, &refs, &u32::MAX, &soroban_sdk::vec![&env]);
    assert_eq!(
        page.next_cursor,
        Some(u32::MAX),
        "a full page at the cursor boundary must saturate instead of overflowing"
    );
}

/// A page shorter than `MAX_PAYMENTS_BATCH` must report `next_cursor: None`,
/// signalling the caller's reference set has been fully consumed (issue #982).
#[test]
fn get_payments_below_cap_reports_no_next_cursor() {
    let (env, _gov, _gov_admins, settle_client, settle_admins, merchant) = setup_both();
    settle_client.register_merchant(&settle_admins, &merchant);

    let reference = BytesN::<32>::from_array(&env, &[7u8; 32]);
    settle_client.store_payment_reference(&merchant, &reference, &1_000);
    let refs = soroban_sdk::vec![&env, reference];

    let page = settle_client.get_payments(&merchant, &refs, &0, &soroban_sdk::vec![&env]);
    assert_eq!(page.records.len(), 1);
    assert_eq!(
        page.next_cursor, None,
        "a page shorter than the cap must report no next cursor"
    );
}

// ---------------------------------------------------------------------------
// Issue 703: Batch get_payments must extend payment TTLs like the singular
// get_payment_reference path does — otherwise indexers that exclusively use
// the batch API have their records silently expire.
// ---------------------------------------------------------------------------

/// Reproduces the bug directly: before the fix, `get_payments` never called
/// `extend_ttl`, so a record's live-until ledger sat frozen at whatever the
/// last write/single-read left it at. This drives the ledger far enough past
/// the store to make the record's TTL fall below `PAYMENT_TTL_THRESHOLD`,
/// then confirms a batch read still restores it to the full
/// `PAYMENT_TTL_BUMP` policy, exactly like `get_payment_reference` does.
#[test]
fn get_payments_extends_ttl_for_every_retrieved_record() {
    use crate::types::DataKey;

    let (env, _gov, _gov_admins, settle_client, settle_admins, merchant) = setup_both();
    settle_client.register_merchant(&settle_admins, &merchant);

    let ref_a = BytesN::<32>::from_array(&env, &[41u8; 32]);
    let ref_b = BytesN::<32>::from_array(&env, &[42u8; 32]);
    settle_client.store_payment_reference(&merchant, &ref_a, &1_000);
    settle_client.store_payment_reference(&merchant, &ref_b, &2_000);

    let key_a = DataKey::Payment(merchant.clone(), ref_a.clone());
    let key_b = DataKey::Payment(merchant.clone(), ref_b.clone());

    // Let enough ledgers pass that the records' remaining TTL drops below
    // PAYMENT_TTL_THRESHOLD, so a subsequent extend_ttl call is guaranteed
    // to actually write (extend_ttl is a no-op above the threshold).
    env.ledger().with_mut(|l| {
        l.sequence_number += PAYMENT_TTL_BUMP - PAYMENT_TTL_THRESHOLD + 1;
    });
    let seq_before_batch = env.ledger().sequence();

    let live_until_a_before = env.as_contract(&settle_client.address, || {
        env.storage().persistent().get_ttl(&key_a)
    });
    assert!(
        live_until_a_before < seq_before_batch + PAYMENT_TTL_THRESHOLD,
        "test setup must have decayed the TTL below the threshold first"
    );

    // The batch read is the only touch point — this is the call under test.
    let refs = soroban_sdk::vec![&env, ref_a.clone(), ref_b.clone()];
    let batch = settle_client.get_payments(&merchant, &refs, &0, &soroban_sdk::vec![&env]);
    assert_eq!(batch.records.len(), 2);

    let live_until_a_after = env.as_contract(&settle_client.address, || {
        env.storage().persistent().get_ttl(&key_a)
    });
    let live_until_b_after = env.as_contract(&settle_client.address, || {
        env.storage().persistent().get_ttl(&key_b)
    });

    // `get_ttl()` reports the *remaining* TTL, so a successful bump lands the
    // entry exactly `PAYMENT_TTL_BUMP` ledgers from the current sequence.
    assert!(
        live_until_a_after >= PAYMENT_TTL_BUMP,
        "get_payments must extend_ttl every resolved record: ref_a remaining TTL {} < PAYMENT_TTL_BUMP ({PAYMENT_TTL_BUMP})",
        live_until_a_after
    );
    assert!(
        live_until_b_after >= PAYMENT_TTL_BUMP,
        "get_payments must extend_ttl every resolved record: ref_b remaining TTL {} < PAYMENT_TTL_BUMP ({PAYMENT_TTL_BUMP})",
        live_until_b_after
    );
}

/// The issue's acceptance criteria explicitly calls for parity: fetching a
/// record via the batch API vs the singular API must leave it with the same
/// TTL outcome. This stores two identical-aged records, reads one back
/// through each API after the same decay, and checks both land on the same
/// live-until ledger.
#[test]
fn batch_and_singular_reads_yield_identical_ttl_outcomes() {
    use crate::types::DataKey;

    let (env, _gov, _gov_admins, settle_client, settle_admins, merchant) = setup_both();
    settle_client.register_merchant(&settle_admins, &merchant);

    let ref_single = BytesN::<32>::from_array(&env, &[51u8; 32]);
    let ref_batch = BytesN::<32>::from_array(&env, &[52u8; 32]);
    settle_client.store_payment_reference(&merchant, &ref_single, &1_000);
    settle_client.store_payment_reference(&merchant, &ref_batch, &1_000);

    env.ledger().with_mut(|l| {
        l.sequence_number += PAYMENT_TTL_BUMP - PAYMENT_TTL_THRESHOLD + 1;
    });

    // One record goes through get_payment_reference, the other through
    // get_payments, from the same starting TTL and the same ledger sequence.
    settle_client.get_payment_reference(
        &merchant,
        &ref_single,
        &soroban_sdk::vec![&env, merchant.clone()],
    );
    let refs = soroban_sdk::vec![&env, ref_batch.clone()];
    settle_client.get_payments(&merchant, &refs, &0, &soroban_sdk::vec![&env]);

    let key_single = DataKey::Payment(merchant.clone(), ref_single);
    let key_batch = DataKey::Payment(merchant.clone(), ref_batch);
    let live_until_single = env.as_contract(&settle_client.address, || {
        env.storage().persistent().get_ttl(&key_single)
    });
    let live_until_batch = env.as_contract(&settle_client.address, || {
        env.storage().persistent().get_ttl(&key_batch)
    });

    assert_eq!(
        live_until_single, live_until_batch,
        "batch and singular reads must leave the record with an identical live-until ledger"
    );
}

// ---------------------------------------------------------------------------
// Issue 497: Off-chain Settlement Readiness
// ---------------------------------------------------------------------------

#[test]
fn off_chain_settlement_readiness_logic() {
    let (env, _gov, _gov_admins, settle_client, settle_admins, merchant) = setup_both();
    settle_client.register_merchant(&settle_admins, &merchant);

    // Rule with 10 ledger delay
    let rule = SettlementRule {
        platform_fee_bps: 100,
        network_fee_bps: 50,
        settlement_delay_ledger: 10,
        auto_settle: true,
    };
    settle_client.set_default_rule(&settle_admins, &rule);

    let reference = BytesN::<32>::from_array(&env, &[1u8; 32]);
    env.ledger().with_mut(|l| l.sequence_number = 1000);
    settle_client.store_payment_reference(&merchant, &reference, &10_000);

    let record = settle_client
        .get_payment_reference(&merchant, &reference, &soroban_sdk::vec![&env])
        .unwrap();
    assert_eq!(record.ledger, 1000);
    assert_eq!(record.settlement_delay_ledger, 10);

    // Demonstrate off-chain readiness check
    let is_ready = |current_ledger: u32, r: &PaymentRecord| -> bool {
        current_ledger >= r.ledger + r.settlement_delay_ledger
    };

    assert!(!is_ready(1009, &record), "Not ready before delay");
    assert!(is_ready(1010, &record), "Ready at exact delay ledger");
    assert!(is_ready(1011, &record), "Ready after delay");
}

/// `set_settlement_rule` captures the previous rule in the
/// `settlement_rule_updated` event payload instead of emitting a separate
/// `bootstrap_fallback` event, even when nothing was configured before and the
/// effective previous rule is the bootstrap default (issue #689).
#[test]
fn set_settlement_rule_skips_fallback_event_and_emits_updated() {
    let (env, _gov_client, _gov_admins, settle_client, settle_admins, merchant) = setup_both();
    settle_client.register_merchant(&settle_admins, &merchant);

    let rule = SettlementRule {
        platform_fee_bps: 120,
        network_fee_bps: 20,
        settlement_delay_ledger: 10,
        auto_settle: false,
    };
    settle_client.set_settlement_rule(&settle_admins, &merchant, &rule);

    let events = env.events().all();
    let mut update_found = false;

    for i in 0..events.len() {
        let (_contract, topics, _data) = events.get(i).unwrap();
        if topics.is_empty() {
            continue;
        }
        let sym = Symbol::from_val(&env, &topics.get(0).unwrap());
        if sym == Symbol::new(&env, bettapay_common::events::BOOTSTRAP_FALLBACK_EVENT) {
            panic!("bootstrap_fallback must not be emitted on the rule-storage path (issue #689)");
        } else if sym == Symbol::new(&env, bettapay_common::events::SETTLEMENT_RULE_UPDATED_EVENT) {
            update_found = true;
        }
    }

    assert!(update_found, "settlement_rule_updated event missing");
}

// ---------------------------------------------------------------------------
// get_effective_rule (issue #525)
// ---------------------------------------------------------------------------

/// When a merchant has no specific rule but a global default exists,
/// `get_settlement_rule` returns `None` while `get_effective_rule`
/// resolves the global default — demonstrating the divergence.
#[test]
fn get_effective_rule_resolves_global_default_for_merchant_without_rule() {
    let (env, _gov_client, _gov_admins, settle_client, settle_admins, merchant) = setup_both();
    settle_client.register_merchant(&settle_admins, &merchant);

    let default_rule = SettlementRule {
        platform_fee_bps: 400,
        network_fee_bps: 150,
        settlement_delay_ledger: 5,
        auto_settle: true,
    };
    settle_client.set_default_rule(&settle_admins, &default_rule);

    // get_settlement_rule returns None — no merchant-specific rule stored.
    assert!(settle_client.get_settlement_rule(&merchant).is_none());

    // get_effective_rule resolves through the global default.
    let effective = settle_client.get_effective_rule(&merchant);
    assert_eq!(effective.platform_fee_bps, 400);
    assert_eq!(effective.network_fee_bps, 150);
    assert_eq!(effective.settlement_delay_ledger, 5);
    assert!(
        effective.auto_settle,
        "effective rule must carry auto_settle"
    );

    let _ = env;
}

// ---------------------------------------------------------------------------
// Issue #746: Payments survive when governance traps
// ---------------------------------------------------------------------------

/// When governance traps during a payment operation, the settlement contract
/// must still process the payment by falling back to the cached or bootstrap
/// rule, rather than propagating the governance failure to the caller.
/// This ensures payment operations remain resilient to governance outages
/// (issue #746).
#[test]
fn payments_survive_broken_governance_with_cached_config() {
    use crate::types::DataKey;

    let env = Env::default();
    env.mock_all_auths();

    let gov_admin = Address::generate(&env);
    let gov_recovery = Address::generate(&env);
    let gov_admins = soroban_sdk::vec![&env, gov_admin.clone()];
    let gov_id = env.register_contract(None, GovernanceContract);
    let gov_client = GovernanceContractClient::new(&env, &gov_id);
    let deployer = Address::generate(&env);
    gov_client.init(&deployer, &gov_admins, &1, &gov_recovery);

    gov_client.set_fee_config(
        &gov_admins,
        &GovFeeConfig {
            platform_fee_bps: 250,
            network_fee_bps: 50,
        },
    );

    let settle_admin = Address::generate(&env);
    let settle_recovery = Address::generate(&env);
    let settle_admins = soroban_sdk::vec![&env, settle_admin.clone()];
    let merchant = Address::generate(&env);
    let settle_id = env.register_contract(None, SettlementContract);
    let settle_client = SettlementContractClient::new(&env, &settle_id);
    let deployer = Address::generate(&env);
    settle_client.init(&deployer, &settle_admins, &1, &gov_id, &settle_recovery);
    settle_client.register_merchant(&settle_admins, &merchant);

    let reference = BytesN::<32>::from_array(&env, &[44u8; 32]);
    let amount: i128 = 10_000;

    let split = settle_client.store_payment_reference(&merchant, &reference, &amount);
    assert_eq!(split.platform_fee_amount, 250);
    assert_eq!(split.network_fee_amount, 50);
    assert_eq!(split.merchant_payout_amount, 9_700);

    let panicking_gov = super::register_governance_with_mode(&env, super::MockGovMode::Trap);
    env.as_contract(&settle_id, || {
        env.storage()
            .instance()
            .set(&DataKey::Governance, &panicking_gov);
    });

    let reference2 = BytesN::<32>::from_array(&env, &[45u8; 32]);
    let split2 = settle_client.store_payment_reference(&merchant, &reference2, &amount);

    assert_eq!(
        split2.platform_fee_amount, 250,
        "payment must survive governance trap by using cached config"
    );
    assert_eq!(
        split2.network_fee_amount, 50,
        "payment must survive governance trap by using cached config"
    );
    assert_eq!(split2.merchant_payout_amount, 9_700);

    let record = settle_client
        .get_payment_reference(&merchant, &reference2, &soroban_sdk::vec![&env])
        .expect("payment record must exist despite governance trap");
    assert_eq!(record.platform_fee_bps, 250);
    assert_eq!(record.network_fee_bps, 50);
}

// ---------------------------------------------------------------------------
// Issue #971: End-to-end payment lifecycle test
// ---------------------------------------------------------------------------

/// Registers a merchant, sets a merchant-specific settlement rule, stores a
/// payment, and reads it back — asserting the fee split, the PaymentRecord
/// snapshot, and the ordered emission of `merchant_registered`,
/// `settlement_rule_updated`, and `payment_stored` events.
#[test]
fn end_to_end_payment_lifecycle_asserts_event_order() {
    let (env, _gov_client, _gov_admins, settle_client, settle_admins, merchant) = setup_both();

    // 1. Register a merchant.
    settle_client.register_merchant(&settle_admins, &merchant);

    // 2. Set a merchant-specific settlement rule.
    let rule = SettlementRule {
        platform_fee_bps: 250,
        network_fee_bps: 50,
        settlement_delay_ledger: 20,
        auto_settle: false,
    };
    settle_client.set_settlement_rule(&settle_admins, &merchant, &rule);

    // 3. Store a payment reference.
    let reference = BytesN::<32>::from_array(&env, &[42u8; 32]);
    let amount: i128 = 10_000;
    let split = settle_client.store_payment_reference(&merchant, &reference, &amount);

    // 4. Assert the fee split matches expectations exactly, printing actual and
    //    expected amounts on a failing assertion for easy debugging.
    let denom = 10_000i128;
    let expected_platform = (amount * rule.platform_fee_bps as i128 + denom - 1) / denom;
    let expected_network = (amount * rule.network_fee_bps as i128 + denom - 1) / denom;
    let expected_merchant = (amount - expected_platform - expected_network).max(0);
    assert_eq!(
        split.platform_fee_amount, expected_platform,
        "platform fee mismatch: expected {}, got {}",
        expected_platform, split.platform_fee_amount
    );
    assert_eq!(
        split.network_fee_amount, expected_network,
        "network fee mismatch: expected {}, got {}",
        expected_network, split.network_fee_amount
    );
    assert_eq!(
        split.merchant_payout_amount, expected_merchant,
        "merchant amount mismatch: expected {}, got {}",
        expected_merchant, split.merchant_payout_amount
    );
    assert_eq!(
        split.platform_fee_amount + split.network_fee_amount + split.merchant_payout_amount,
        split.gross_amount,
        "fee legs plus merchant amount must reconstruct the gross amount"
    );

    // 5. Read the payment back and assert the PaymentRecord snapshot matches.
    let record = settle_client
        .get_payment_reference(&merchant, &reference, &soroban_sdk::vec![&env])
        .expect("payment record must exist");
    assert_eq!(record.amount, amount);
    assert_eq!(record.merchant, merchant);
    assert_eq!(record.platform_fee_amount, split.platform_fee_amount);
    assert_eq!(record.network_fee_amount, split.network_fee_amount);
    assert_eq!(record.merchant_payout_amount, split.merchant_payout_amount);
    assert_eq!(record.platform_fee_bps, rule.platform_fee_bps);
    assert_eq!(record.network_fee_bps, rule.network_fee_bps);
    assert_eq!(record.settlement_delay_ledger, rule.settlement_delay_ledger);
    assert_eq!(record.auto_settle, rule.auto_settle);

    // 6. Assert the payment_stored event's data payload is the PaymentRecord.
    let events = env.events().all();
    let mut payment_stored_found = false;
    for i in 0..events.len() {
        let (_contract, event_topics, data) = events.get(i).unwrap();
        if event_topics.is_empty() {
            continue;
        }
        let sym = Symbol::from_val(&env, &event_topics.get(0).unwrap());
        if sym == Symbol::new(&env, bettapay_common::events::PAYMENT_STORED_EVENT) {
            let payload: PaymentRecord = PaymentRecord::try_from_val(&env, &data).unwrap();
            assert_eq!(payload.amount, amount);
            assert_eq!(payload.merchant, merchant);
            assert_eq!(payload.platform_fee_amount, split.platform_fee_amount);
            assert_eq!(payload.network_fee_amount, split.network_fee_amount);
            assert_eq!(payload.merchant_payout_amount, split.merchant_payout_amount);
            payment_stored_found = true;
            break;
        }
    }
    assert!(payment_stored_found, "payment_stored event must be emitted");

    // 7. Assert events are emitted in order:
    //    merchant_registered -> settlement_rule_updated -> payment_stored.
    let mut reg_idx: Option<u32> = None;
    let mut rule_idx: Option<u32> = None;
    let mut pay_idx: Option<u32> = None;
    for i in 0..events.len() {
        let (_contract, event_topics, _data) = events.get(i).unwrap();
        if event_topics.is_empty() {
            continue;
        }
        let sym = Symbol::from_val(&env, &event_topics.get(0).unwrap());
        if sym == Symbol::new(&env, bettapay_common::events::MERCHANT_REGISTERED_EVENT)
            && reg_idx.is_none()
        {
            reg_idx = Some(i);
        }
        if sym == Symbol::new(&env, bettapay_common::events::SETTLEMENT_RULE_UPDATED_EVENT)
            && rule_idx.is_none()
        {
            rule_idx = Some(i);
        }
        if sym == Symbol::new(&env, bettapay_common::events::PAYMENT_STORED_EVENT)
            && pay_idx.is_none()
        {
            pay_idx = Some(i);
        }
    }
    assert!(
        reg_idx.is_some(),
        "merchant_registered event must be emitted"
    );
    assert!(
        rule_idx.is_some(),
        "settlement_rule_updated event must be emitted"
    );
    assert!(pay_idx.is_some(), "payment_stored event must be emitted");
    assert!(
        reg_idx.unwrap() < rule_idx.unwrap(),
        "merchant_registered must precede settlement_rule_updated"
    );
    assert!(
        rule_idx.unwrap() < pay_idx.unwrap(),
        "settlement_rule_updated must precede payment_stored"
    );
}

// ---------------------------------------------------------------------------
// Issue #970: Integration test deploying both contracts together
// ---------------------------------------------------------------------------

/// Deploy both governance and settlement contracts in one Env, initialize
/// both with settlement pointing to governance, set a governance FeeConfig,
/// set a settlement rule, register a merchant, store a payment, read it back,
/// and assert the fee split matches the governance-bounded rule.
#[test]
fn both_contracts_deployed_together_enforce_governance_fees_on_payment() {
    let (env, gov_client, gov_admins, settle_client, settle_admins, merchant) = setup_both();

    // 1. Governance publishes a fee config (protocol-wide ceiling).
    let gov_config = GovFeeConfig {
        platform_fee_bps: 200,
        network_fee_bps: 80,
    };
    gov_client.set_fee_config(&gov_admins, &gov_config);

    // 2. Settlement sets a merchant-specific rule (under governance ceiling).
    settle_client.register_merchant(&settle_admins, &merchant);
    let settlement_rule = SettlementRule {
        platform_fee_bps: 150,
        network_fee_bps: 50,
        settlement_delay_ledger: 10,
        auto_settle: true,
    };
    settle_client.set_settlement_rule(&settle_admins, &merchant, &settlement_rule);

    // 3. Store a payment reference.
    let reference = BytesN::<32>::from_array(&env, &[99u8; 32]);
    let amount: i128 = 10_000;
    let split = settle_client.store_payment_reference(&merchant, &reference, &amount);

    // 4. Read the payment back.
    let record = settle_client
        .get_payment_reference(&merchant, &reference, &soroban_sdk::vec![&env])
        .expect("payment must be readable");

    // 5. Assert the fee split matches the settlement rule (within governance bounds).
    assert_eq!(record.amount, amount);
    assert_eq!(record.merchant, merchant);
    assert_eq!(record.platform_fee_bps, settlement_rule.platform_fee_bps);
    assert_eq!(record.network_fee_bps, settlement_rule.network_fee_bps);

    let expected_platform =
        (amount * settlement_rule.platform_fee_bps as i128 + 10_000 - 1) / 10_000;
    let expected_network = (amount * settlement_rule.network_fee_bps as i128 + 10_000 - 1) / 10_000;
    let expected_merchant = (amount - expected_platform - expected_network).max(0);

    assert_eq!(split.platform_fee_amount, expected_platform);
    assert_eq!(split.network_fee_amount, expected_network);
    assert_eq!(split.merchant_payout_amount, expected_merchant);

    assert_eq!(record.platform_fee_amount, split.platform_fee_amount);
    assert_eq!(record.network_fee_amount, split.network_fee_amount);
    assert_eq!(record.merchant_payout_amount, split.merchant_payout_amount);

    // Both rules are stored for later reference.
    assert_eq!(gov_client.get_fee_config().unwrap().platform_fee_bps, 200);
    assert_eq!(
        settle_client
            .get_settlement_rule(&merchant)
            .unwrap()
            .platform_fee_bps,
        150
    );
}

// ---------------------------------------------------------------------------
// Issue #899: auto_settle round-trip on the default rule
// ---------------------------------------------------------------------------

/// The `auto_settle` flag on a stored default rule must persist, propagate
/// through `get_effective_rule` for a merchant with no override, and be
/// snapshotted onto every `PaymentRecord` written under that rule — for both
/// `true` and `false`. The `true` leg is what catches a dropped field: a
/// missing write or read would silently fall back to `false`.
#[test]
fn default_rule_auto_settle_round_trips_to_effective_rule_and_payment() {
    let (env, client, admins, merchant) = super::setup();
    client.register_merchant(&admins, &merchant);

    // Documented baseline: the bootstrap rule never auto-settles.
    const { assert!(!BOOTSTRAP_DEFAULT_RULE.auto_settle) };
    assert!(!client.get_effective_rule(&merchant).auto_settle);

    for (i, auto_settle) in [true, false].into_iter().enumerate() {
        let rule = SettlementRule {
            platform_fee_bps: 200,
            network_fee_bps: 30,
            settlement_delay_ledger: 12,
            auto_settle,
        };
        client.set_default_rule(&admins, &rule);

        let stored = client
            .get_default_rule()
            .expect("default rule must be stored");
        assert_eq!(stored.auto_settle, auto_settle);
        super::assert_rule_eq(&stored, &rule, "get_default_rule");

        // No merchant override exists, so the effective rule is the default.
        assert!(client.get_settlement_rule(&merchant).is_none());
        assert_eq!(
            client.get_effective_rule(&merchant).auto_settle,
            auto_settle
        );

        let reference = BytesN::<32>::from_array(&env, &[0x90 + i as u8; 32]);
        client.store_payment_reference(&merchant, &reference, &10_000);
        let record = client
            .get_payment_reference(&merchant, &reference, &soroban_sdk::vec![&env])
            .expect("payment record must exist");
        assert_eq!(record.auto_settle, auto_settle);
        assert_eq!(record.settlement_delay_ledger, rule.settlement_delay_ledger);
    }
}

// ---------------------------------------------------------------------------
// Issue #900: effective-rule precedence
// ---------------------------------------------------------------------------

/// Walks every rung of the resolution chain in one environment, configuring
/// each source in turn: bootstrap → governance fee config → global default →
/// merchant override, then clears the override to drop back to the default.
/// At every step `get_effective_rule`, `read_rule_or_default` and
/// `read_rule_or_default_no_bump` must agree.
#[test]
fn effective_rule_precedence_walks_all_four_rungs() {
    use super::mock_governance::MockGovernanceClient;
    use crate::storage::{read_rule_or_default, read_rule_or_default_no_bump};

    let env = Env::default();
    env.mock_all_auths();

    let governance = super::register_governance(&env);
    let gov = MockGovernanceClient::new(&env, &governance);
    let admins = soroban_sdk::vec![&env, Address::generate(&env)];
    let merchant = Address::generate(&env);
    let contract_id = env.register_contract(None, SettlementContract);
    let client = SettlementContractClient::new(&env, &contract_id);
    client.init(
        &Address::generate(&env),
        &admins,
        &1,
        &governance,
        &Address::generate(&env),
    );
    client.register_merchant(&admins, &merchant);

    let assert_resolves_to = |expected: &SettlementRule, rung: &str| {
        super::assert_rule_eq(&client.get_effective_rule(&merchant), expected, rung);
        env.as_contract(&contract_id, || {
            super::assert_rule_eq(
                &read_rule_or_default(&env, merchant.clone()),
                expected,
                rung,
            );
            super::assert_rule_eq(
                &read_rule_or_default_no_bump(&env, merchant.clone()),
                expected,
                rung,
            );
        });
    };

    // Rung 4: nothing configured and governance has no fee config.
    assert_resolves_to(&BOOTSTRAP_DEFAULT_RULE, "bootstrap");

    // Rung 3: governance fee config only. Timing fields are fixed by design.
    gov.set_fee_config(&crate::GovFeeConfig {
        platform_fee_bps: 300,
        network_fee_bps: 40,
    });
    let gov_rule = SettlementRule {
        platform_fee_bps: 300,
        network_fee_bps: 40,
        settlement_delay_ledger: 0,
        auto_settle: false,
    };
    assert_resolves_to(&gov_rule, "governance");

    // Rung 2: a global default outranks governance.
    let default_rule = SettlementRule {
        platform_fee_bps: 200,
        network_fee_bps: 30,
        settlement_delay_ledger: 7,
        auto_settle: true,
    };
    client.set_default_rule(&admins, &default_rule);
    assert_resolves_to(&default_rule, "global default");

    // Rung 1: a merchant override outranks everything.
    let merchant_rule = SettlementRule {
        platform_fee_bps: 150,
        network_fee_bps: 20,
        settlement_delay_ledger: 3,
        auto_settle: false,
    };
    client.set_settlement_rule(&admins, &merchant, &merchant_rule);
    assert_resolves_to(&merchant_rule, "merchant override");

    // Clearing the override falls back to the global default.
    client.clear_settlement_rule(&admins, &merchant);
    assert_resolves_to(&default_rule, "after clear_settlement_rule");
}

// Issue #896: get_payments ordering is positional
// ---------------------------------------------------------------------------

/// `get_payments` resolves refs in the exact order the caller passed them:
/// `records[i]` corresponds to the i-th *existing* ref, regardless of the
/// order the payments were stored in. Refs with no stored record are omitted
/// (no placeholder), so indexers can map results back to their input by
/// walking `refs` and skipping the ones they know are missing. The
/// `MAX_PAYMENTS_BATCH` cap still applies to the input length.
#[test]
fn get_payments_returns_records_in_input_ref_order() {
    let (env, _gov, _gov_admins, settle_client, settle_admins, merchant) = setup_both();
    settle_client.register_merchant(&settle_admins, &merchant);
    let no_signers = soroban_sdk::vec![&env];

    let r1 = BytesN::<32>::from_array(&env, &[1u8; 32]);
    let r2 = BytesN::<32>::from_array(&env, &[2u8; 32]);
    let r3 = BytesN::<32>::from_array(&env, &[3u8; 32]);
    let r4 = BytesN::<32>::from_array(&env, &[4u8; 32]);
    let missing_a = BytesN::<32>::from_array(&env, &[0xA0u8; 32]);
    let missing_b = BytesN::<32>::from_array(&env, &[0xB0u8; 32]);

    // Distinct amounts identify each record. Store in ascending ref order.
    settle_client.store_payment_reference(&merchant, &r1, &1_000);
    settle_client.store_payment_reference(&merchant, &r2, &2_000);
    settle_client.store_payment_reference(&merchant, &r3, &3_000);
    settle_client.store_payment_reference(&merchant, &r4, &4_000);

    let amounts = |page: &PaymentsPage| -> alloc::vec::Vec<i128> {
        page.records.iter().map(|rec| rec.amount).collect()
    };

    // A non-sorted input order is reflected verbatim in the output.
    let refs = soroban_sdk::vec![&env, r3.clone(), r1.clone(), r4.clone(), r2.clone()];
    let page = settle_client.get_payments(&merchant, &refs, &0, &no_signers);
    assert_eq!(amounts(&page), [3_000, 1_000, 4_000, 2_000]);
    for rec in page.records.iter() {
        assert_eq!(rec.merchant, merchant);
    }

    // Reversing the input reverses the output: ordering is positional, not
    // storage or insertion order.
    let refs = soroban_sdk::vec![&env, r2.clone(), r4.clone(), r1.clone(), r3.clone()];
    let page = settle_client.get_payments(&merchant, &refs, &0, &no_signers);
    assert_eq!(amounts(&page), [2_000, 4_000, 1_000, 3_000]);

    // Mixed existing and missing refs: missing ones are dropped and the
    // surviving records keep their relative input order.
    let refs = soroban_sdk::vec![
        &env,
        missing_a.clone(),
        r4.clone(),
        missing_b.clone(),
        r1.clone(),
        r3.clone(),
        missing_a.clone(),
    ];
    let page = settle_client.get_payments(&merchant, &refs, &0, &no_signers);
    assert_eq!(amounts(&page), [4_000, 1_000, 3_000]);
    assert_eq!(page.next_cursor, None);

    // Omission is consistent: the same mixed input yields the same output.
    let again = settle_client.get_payments(&merchant, &refs, &0, &no_signers);
    assert_eq!(amounts(&again), amounts(&page));

    // An all-missing input yields an empty page rather than an error.
    let refs = soroban_sdk::vec![&env, missing_a, missing_b];
    let page = settle_client.get_payments(&merchant, &refs, &0, &no_signers);
    assert_eq!(page.records.len(), 0);

    // The batch cap still rejects oversized requests.
    let mut oversized = Vec::new(&env);
    for _ in 0..=MAX_PAYMENTS_BATCH {
        oversized.push_back(r1.clone());
    }
    assert_eq!(
        settle_client
            .try_get_payments(&merchant, &oversized, &0, &no_signers)
            .err(),
        Some(Ok(SettlementError::BatchTooLarge.into()))
    );
}

// ---------------------------------------------------------------------------
// Soroban budget: store_payment_reference (issue #1277)
// ---------------------------------------------------------------------------

/// Soroban mainnet per-transaction limits (CPU instructions, memory bytes).
const MAINNET_CPU_LIMIT: u64 = 100_000_000;
const MAINNET_MEM_LIMIT: u64 = 41_943_040;

/// `store_payment_reference` is the payment recording path (there is no
/// separate settle entry point: the settlement split is computed and stored
/// in the same call). Measures its CPU and memory use against a fresh budget,
/// logs it, and requires it to stay below half of the mainnet limits so
/// governance fee lookups and future growth keep comfortable headroom. The
/// call does one keyed read/write per record, so an O(n) scan would show up
/// here as a jump in CPU between the first and the 50th payment.
#[test]
fn store_payment_reference_budget_stays_below_half_of_mainnet_limits() {
    let (env, _gov_client, _gov_admins, settle_client, settle_admins, merchant) = setup_both();
    settle_client.register_merchant(&settle_admins, &merchant);

    let measure = |tag: u8| -> (u64, u64) {
        let payment_ref = BytesN::<32>::from_array(&env, &[tag; 32]);
        env.budget().reset_default();
        settle_client.store_payment_reference(&merchant, &payment_ref, &10_000);
        (
            env.budget().cpu_instruction_cost(),
            env.budget().memory_bytes_cost(),
        )
    };

    let (first_cpu, first_mem) = measure(1);
    for tag in 2..50u8 {
        measure(tag);
    }
    let (late_cpu, late_mem) = measure(50);

    std::println!(
        "store_payment_reference budget: first cpu={first_cpu} mem={first_mem}; 50th cpu={late_cpu} mem={late_mem}"
    );

    assert!(late_cpu < MAINNET_CPU_LIMIT / 2, "CPU {late_cpu} must stay below half the mainnet limit");
    assert!(late_mem < MAINNET_MEM_LIMIT / 2, "memory {late_mem} must stay below half the mainnet limit");
    // Cost must not grow with the number of stored payments (no storage scans).
    assert!(
        late_cpu <= first_cpu + first_cpu / 2,
        "CPU grew from {first_cpu} to {late_cpu} as records accumulated"
    );
}
