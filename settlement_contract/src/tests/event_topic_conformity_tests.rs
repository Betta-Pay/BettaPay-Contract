//! Issue #567: settlement previously scattered its event topic names as
//! inline string literals, independently of governance's topic vocabulary.
//! Every topic used by either contract is now defined once in
//! `bettapay_common::events` — the shared event-topic registry — and both
//! contracts construct their topic `Symbol`s from that registry instead of
//! an inline literal. (The `pause`/`unpause`/`admin_transferred`/recovery
//! subset of that drift was already fixed by #518, which routed both
//! contracts through the `emit_*` helpers; this module covers the rest of
//! the registry — the topics #518 didn't touch.)
//!
//! This module walks the settlement contract's entry points and asserts
//! each emitted `topic[0]` equals the corresponding registry constant, so it
//! fails again if a call site regresses to a hand-rolled string.

use crate::*;
use soroban_sdk::testutils::{Address as _, Events, Ledger};
use soroban_sdk::xdr::ToXdr;
use soroban_sdk::{Address, BytesN, Env, FromVal, Symbol, TryFromVal, Val};

use bettapay_common::events;

use super::{register_governance, setup};

/// Returns the topic[0] `Symbol` of the most recently emitted event.
fn last_topic(env: &Env) -> Symbol {
    let (_, topics, _) = env.events().all().last().unwrap();
    Symbol::from_val(env, &topics.get(0).unwrap())
}

/// Returns the data payload of the most recent `settlement_rule_cleared`
/// event emitted so far.
fn last_settlement_rule_cleared_data(env: &Env) -> Val {
    let events = env.events().all();
    let mut found = None;
    for i in 0..events.len() {
        let (_contract, topics, data) = events.get(i).unwrap();
        if !topics.is_empty()
            && Symbol::from_val(env, &topics.get(0).unwrap())
                == Symbol::new(env, events::SETTLEMENT_RULE_CLEARED_EVENT)
        {
            found = Some(data);
        }
    }
    found.expect("settlement_rule_cleared event must have been emitted")
}

/// Issue #491: `clear_settlement_rule` used to emit `(admin, removed, fallback)`
/// while the unregister path emitted `(admin, old_rule)` under the same
/// `settlement_rule_cleared` topic — two arities for one event name, which
/// breaks indexers. Both paths now publish through the shared
/// `bettapay_common::events::emit_settlement_rule_cleared` helper, so the two
/// events must carry the same topic and serialize byte-identically.
#[test]
fn settlement_rule_cleared_data_is_identical_across_both_paths() {
    let (env, client, admins, merchant) = setup();
    client.register_merchant(&admins, &merchant);

    let rule = SettlementRule {
        platform_fee_bps: 250,
        network_fee_bps: 50,
        settlement_delay_ledger: 0,
        auto_settle: false,
    };
    let default_rule = SettlementRule {
        platform_fee_bps: 150,
        network_fee_bps: 30,
        settlement_delay_ledger: 0,
        auto_settle: false,
    };
    client.set_settlement_rule(&admins, &merchant, &rule);
    client.set_default_rule(&admins, &default_rule);

    // Path 1: explicit clear_settlement_rule.
    client.clear_settlement_rule(&admins, &merchant);
    let data_clear = last_settlement_rule_cleared_data(&env);

    // Path 2: unregister_merchant removing a merchant that still has a rule.
    client.set_settlement_rule(&admins, &merchant, &rule);
    client.unregister_merchant(&admins, &merchant);
    let data_unregister = last_settlement_rule_cleared_data(&env);

    // Same topic on both paths.
    let events = env.events().all();
    let mut cleared_topics = 0;
    for i in 0..events.len() {
        let (_contract, topics, _data) = events.get(i).unwrap();
        if !topics.is_empty()
            && Symbol::from_val(&env, &topics.get(0).unwrap())
                == Symbol::new(&env, events::SETTLEMENT_RULE_CLEARED_EVENT)
        {
            cleared_topics += 1;
        }
    }
    assert_eq!(cleared_topics, 2, "both paths must emit the same topic");

    // Byte-identical serialization — the acceptance criterion for #491.
    assert_eq!(
        data_clear.to_xdr(&env),
        data_unregister.to_xdr(&env),
        "both removal paths must serialize the settlement_rule_cleared \
         payload identically",
    );

    // The payload still decodes as the canonical (admin, removed, fallback)
    // triple, with the expected values.
    let (admin, removed, fallback): (Address, SettlementRule, SettlementRule) =
        TryFromVal::try_from_val(&env, &data_clear).unwrap();
    assert_eq!(admin, admins.get(0).unwrap());
    assert_eq!(removed.platform_fee_bps, 250);
    assert_eq!(removed.network_fee_bps, 50);
    assert_eq!(fallback.platform_fee_bps, 150);
    assert_eq!(fallback.network_fee_bps, 30);
}

#[test]
fn initialized_uses_canonical_topic() {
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
        &soroban_sdk::vec![&env, admin],
        &1,
        &governance,
        &recovery,
    );

    assert_eq!(
        last_topic(&env),
        Symbol::new(&env, events::INITIALIZED_EVENT)
    );
}

#[test]
fn threshold_changed_uses_canonical_topic() {
    // change_threshold requires `current_threshold + 1` signers (capped at
    // the admin count); a single-admin setup() contract has no valid new
    // threshold to set, so register a two-admin contract directly instead.
    let env = Env::default();
    env.mock_all_auths();
    let admin1 = Address::generate(&env);
    let admin2 = Address::generate(&env);
    let admins = soroban_sdk::vec![&env, admin1, admin2];
    let recovery = Address::generate(&env);
    let governance = register_governance(&env);
    let contract_id = env.register_contract(None, SettlementContract);
    let client = SettlementContractClient::new(&env, &contract_id);
    let deployer = Address::generate(&env);
    client.init(&deployer, &admins, &1, &governance, &recovery);

    client.change_threshold(&admins, &2);
    assert_eq!(
        last_topic(&env),
        Symbol::new(&env, events::THRESHOLD_CHANGED_EVENT)
    );
}

/// The shared `threshold_changed` topic must have one cross-contract payload
/// shape: `(current_threshold, new_threshold)`. Decoding it as a triple (the
/// old settlement shape, which prefixed the caller) must fail, so indexers can
/// use a single decoder for events from either contract.
#[test]
fn threshold_changed_payload_is_canonical() {
    let env = Env::default();
    env.mock_all_auths();
    let admins = soroban_sdk::vec![&env, Address::generate(&env), Address::generate(&env)];
    let recovery = Address::generate(&env);
    let governance = register_governance(&env);
    let contract_id = env.register_contract(None, SettlementContract);
    let client = SettlementContractClient::new(&env, &contract_id);
    let deployer = Address::generate(&env);
    client.init(&deployer, &admins, &1, &governance, &recovery);

    client.change_threshold(&admins, &2);

    let (_, topics, data) = env.events().all().last().unwrap();
    assert_eq!(
        Symbol::from_val(&env, &topics.get(0).unwrap()),
        Symbol::new(&env, events::THRESHOLD_CHANGED_EVENT)
    );
    let (current, new): (u32, u32) = TryFromVal::try_from_val(&env, &data).unwrap();
    assert_eq!((current, new), (1, 2));
}

/// `cancel_all` emits no `op_cancelled` event when none of the supplied
/// operations were pending, and exactly one `(caller, count)` event otherwise.
#[test]
fn cancel_all_emits_event_only_for_nonzero_count() {
    let (env, client, admins, merchant) = setup();
    let scheduled = Operation::RegisterMerchant(merchant);
    client.schedule(&admins, &scheduled, &DEFAULT_TIMELOCK_DELAY_SECONDS);

    // An unscheduled operation matches nothing: return 0, emit nothing.
    let unrelated = Operation::UnregisterMerchant(Address::generate(&env));
    let before = env.events().all().len();
    assert_eq!(
        client.cancel_all(&admins, &soroban_sdk::vec![&env, unrelated]),
        0
    );
    assert_eq!(
        env.events().all().len(),
        before,
        "a no-op cancel_all must emit no event"
    );

    // Cancelling the actually scheduled operation emits one event.
    let before = env.events().all().len();
    assert_eq!(
        client.cancel_all(&admins, &soroban_sdk::vec![&env, scheduled]),
        1
    );
    let emitted = env.events().all();
    assert_eq!(emitted.len() - before, 1);
    let (_, topics, data) = emitted.get(emitted.len() - 1).unwrap();
    assert_eq!(
        Symbol::from_val(&env, &topics.get(0).unwrap()),
        Symbol::new(&env, events::OP_CANCELLED_EVENT)
    );
    let (caller, cancelled): (Address, u32) = TryFromVal::try_from_val(&env, &data).unwrap();
    assert_eq!(caller, admins.get(0).unwrap());
    assert_eq!(cancelled, 1);
}

#[test]
fn upgrade_uses_canonical_topic() {
    // The `contract_upgraded` event is only emitted on a successful upgrade.
    // Since soroban 21.7.7 test environments don't expose a way to upload the
    // current contract's own compiled bytes as a hash, we verify the negative
    // case: a non-conforming wasm (empty, missing `supports_interface`) is
    // rejected before the event is emitted.
    let (env, client, admins, _merchant) = setup();
    let wasm = soroban_sdk::Bytes::from_slice(&env, &[]);
    let bad_hash = env.deployer().upload_contract_wasm(wasm);

    let before = env.events().all().len();
    let result = client.try_upgrade(&admins, &bad_hash);
    assert!(result.is_err(), "non-conforming wasm must be rejected");
    // No event emitted on failure.
    assert_eq!(
        env.events().all().len(),
        before,
        "no event on failed upgrade"
    );
}

#[test]
fn update_governance_uses_canonical_topic() {
    let (env, client, admins, _merchant) = setup();
    let new_governance = register_governance(&env);

    client.update_governance(&admins, &new_governance);
    assert_eq!(
        last_topic(&env),
        Symbol::new(&env, events::GOVERNANCE_UPDATED_EVENT)
    );
}

#[test]
fn merchant_lifecycle_uses_canonical_topics() {
    let (env, client, admins, merchant) = setup();

    client.register_merchant(&admins, &merchant);
    assert_eq!(
        last_topic(&env),
        Symbol::new(&env, events::MERCHANT_REGISTERED_EVENT)
    );

    let rule = SettlementRule {
        platform_fee_bps: 250,
        network_fee_bps: 50,
        settlement_delay_ledger: 0,
        auto_settle: false,
    };
    client.set_settlement_rule(&admins, &merchant, &rule);
    assert_eq!(
        last_topic(&env),
        Symbol::new(&env, events::SETTLEMENT_RULE_UPDATED_EVENT)
    );

    client.clear_settlement_rule(&admins, &merchant);
    assert_eq!(
        last_topic(&env),
        Symbol::new(&env, events::SETTLEMENT_RULE_CLEARED_EVENT)
    );

    // unregister_merchant emits merchant_unregistered as the last event even
    // when it also clears a still-set rule as a side effect.
    client.set_settlement_rule(&admins, &merchant, &rule);
    client.unregister_merchant(&admins, &merchant);
    assert_eq!(
        last_topic(&env),
        Symbol::new(&env, events::MERCHANT_UNREGISTERED_EVENT)
    );
}

/// `register_merchant` must emit a dedicated `merchant_consent` event, with
/// the merchant address as a topic, alongside the existing
/// `merchant_registered` event (issue #978).
#[test]
fn register_merchant_emits_consent_event() {
    let (env, client, admins, merchant) = setup();

    client.register_merchant(&admins, &merchant);

    let events = env.events().all();
    let mut found = false;
    for i in 0..events.len() {
        let (_contract, topics, _data) = events.get(i).unwrap();
        if topics.len() >= 2
            && Symbol::from_val(&env, &topics.get(0).unwrap())
                == Symbol::new(&env, events::MERCHANT_CONSENT_EVENT)
        {
            let topic_merchant = Address::from_val(&env, &topics.get(1).unwrap());
            assert_eq!(
                topic_merchant, merchant,
                "consent topic must carry the merchant address"
            );
            found = true;
        }
    }
    assert!(found, "register_merchant must emit merchant_consent");

    // merchant_registered must still be emitted too.
    assert_eq!(
        last_topic(&env),
        Symbol::new(&env, events::MERCHANT_REGISTERED_EVENT)
    );
}

#[test]
fn default_rule_and_payment_use_canonical_topics() {
    let (env, client, admins, merchant) = setup();

    let rule = SettlementRule {
        platform_fee_bps: 250,
        network_fee_bps: 50,
        settlement_delay_ledger: 0,
        auto_settle: false,
    };
    client.set_default_rule(&admins, &rule);
    assert_eq!(
        last_topic(&env),
        Symbol::new(&env, events::DEFAULT_RULE_UPDATED_EVENT)
    );

    client.register_merchant(&admins, &merchant);
    let reference = BytesN::from_array(&env, &[7; 32]);
    client.store_payment_reference(&merchant, &reference, &1_000);
    assert_eq!(
        last_topic(&env),
        Symbol::new(&env, events::PAYMENT_STORED_EVENT)
    );
}

/// Issue #890: `prune_payment` emits exactly one `payment_pruned` event with
/// the canonical topic and `(merchant, reference)` payload, and stays silent
/// when the record does not exist.
#[test]
fn prune_payment_emits_one_canonical_event_and_none_on_noop() {
    let (env, client, admins, merchant) = setup();
    client.register_merchant(&admins, &merchant);

    let reference = BytesN::from_array(&env, &[9; 32]);
    client.store_payment_reference(&merchant, &reference, &1_000);

    let before = env.events().all().len();
    client.prune_payment(&admins, &merchant, &reference);

    let emitted = env.events().all();
    assert_eq!(
        emitted.len() - before,
        1,
        "a successful prune must emit exactly one event"
    );

    let (_, topics, data) = emitted.get(emitted.len() - 1).unwrap();
    assert_eq!(
        topics.len(),
        3,
        "payment_pruned topics must be (name, merchant, reference)"
    );
    assert_eq!(
        Symbol::from_val(&env, &topics.get(0).unwrap()),
        Symbol::new(&env, events::PAYMENT_PRUNED_EVENT),
        "topic[0] must match the registered constant"
    );
    assert_eq!(
        Address::from_val(&env, &topics.get(1).unwrap()),
        merchant,
        "topic[1] must carry the merchant"
    );
    assert_eq!(
        BytesN::<32>::from_val(&env, &topics.get(2).unwrap()),
        reference,
        "topic[2] must carry the payment reference"
    );

    let (payload_merchant, payload_reference): (Address, BytesN<32>) =
        TryFromVal::try_from_val(&env, &data).unwrap();
    assert_eq!(payload_merchant, merchant, "payload merchant must match");
    assert_eq!(payload_reference, reference, "payload reference must match");

    // Pruning an already-removed record is a no-op and must not emit a second
    // event, so indexers cannot observe a prune that removed nothing.
    let before_noop = env.events().all().len();
    client.prune_payment(&admins, &merchant, &reference);
    assert_eq!(
        env.events().all().len(),
        before_noop,
        "pruning a missing record must emit no event"
    );
}

#[test]
fn scheduled_operation_lifecycle_uses_canonical_topics() {
    let (env, client, admins, merchant) = setup();
    let operation = Operation::RegisterMerchant(merchant);

    client.schedule(&admins, &operation, &DEFAULT_TIMELOCK_DELAY_SECONDS);
    assert_eq!(
        last_topic(&env),
        Symbol::new(&env, events::OP_SCHEDULED_EVENT)
    );

    env.ledger()
        .with_mut(|ledger| ledger.timestamp += DEFAULT_TIMELOCK_DELAY_SECONDS);
    client.execute(&admins.get(0).unwrap().clone(), &operation);
    assert_eq!(
        last_topic(&env),
        Symbol::new(&env, events::OP_EXECUTED_EVENT)
    );

    let other_operation = Operation::UnregisterMerchant(Address::generate(&env));
    client.schedule(&admins, &other_operation, &DEFAULT_TIMELOCK_DELAY_SECONDS);
    client.cancel(&admins, &other_operation);
    assert_eq!(
        last_topic(&env),
        Symbol::new(&env, events::OP_CANCELLED_EVENT)
    );
}

/// Issue: only some `Operation` variants had `op_scheduled` event assertions.
/// Every variant must independently emit `op_scheduled` with the operation's
/// hash as its second topic when scheduled.
#[test]
fn op_scheduled_emits_hash_topic_for_every_operation_variant() {
    let (env, client, admins, merchant) = setup();
    client.register_merchant(&admins, &merchant);

    let rule = SettlementRule {
        platform_fee_bps: 100,
        network_fee_bps: 20,
        settlement_delay_ledger: 0,
        auto_settle: false,
    };

    let operations = [
        Operation::UpdateGovernance(Address::generate(&env)),
        Operation::CancelRecovery,
        Operation::TransferAdmin(soroban_sdk::vec![&env, Address::generate(&env)], 1),
        Operation::Upgrade(BytesN::from_array(&env, &[1u8; 32])),
        Operation::RegisterMerchant(Address::generate(&env)),
        Operation::UnregisterMerchant(merchant.clone()),
        Operation::SetSettlementRule(merchant.clone(), rule.clone()),
        Operation::ClearSettlementRule(merchant.clone()),
        Operation::SetDefaultRule(rule.clone()),
    ];
    assert_eq!(
        operations.len(),
        9,
        "all 9 Operation variants must be covered"
    );

    for (index, operation) in operations.into_iter().enumerate() {
        let operation_xdr = operation.clone().to_xdr(&env);
        let expected_hash: BytesN<32> = env.crypto().sha256(&operation_xdr).into();

        client.schedule(&admins, &operation, &DEFAULT_TIMELOCK_DELAY_SECONDS);

        let (_, topics, _) = env.events().all().last().unwrap();
        assert_eq!(
            Symbol::from_val(&env, &topics.get(0).unwrap()),
            Symbol::new(&env, events::OP_SCHEDULED_EVENT),
            "op_scheduled topic missing for variant index {index}"
        );
        let hash_topic: BytesN<32> = BytesN::from_val(&env, &topics.get(1).unwrap());
        assert_eq!(
            hash_topic, expected_hash,
            "op_scheduled hash topic mismatch for variant index {index}"
        );
    }
}

#[test]
fn scheduled_operation_events_identify_the_executor() {
    let (env, client, admins, merchant) = setup();
    let executor = Address::generate(&env);
    let operation = Operation::RegisterMerchant(merchant);

    client.schedule(&admins, &operation, &DEFAULT_TIMELOCK_DELAY_SECONDS);
    env.ledger()
        .with_mut(|ledger| ledger.timestamp += DEFAULT_TIMELOCK_DELAY_SECONDS);
    client.execute(&executor, &operation);

    let events = env.events().all();
    let mut actor = None;
    for i in 0..events.len() {
        let (_contract, topics, data) = events.get(i).unwrap();
        if Symbol::from_val(&env, &topics.get(0).unwrap())
            == Symbol::new(&env, events::MERCHANT_REGISTERED_EVENT)
        {
            actor = Some(Address::from_val(&env, &data));
        }
    }

    assert_eq!(actor, Some(executor));
}

/// The fee hot path falls back to the protocol bootstrap rule when no
/// merchant rule, default rule, or governance fee config is set — without
/// emitting a `bootstrap_fallback` event on every payment (issue #691). The
/// resolved rule is exactly the canonical [`BOOTSTRAP_DEFAULT_RULE`].
#[test]
fn bootstrap_fallback_resolves_without_emitting_event() {
    let (env, client, admins, merchant) = setup();
    client.register_merchant(&admins, &merchant);

    let amount = 1_000i128;
    let rule = crate::BOOTSTRAP_DEFAULT_RULE;
    let denom = 10_000i128;
    let expected_platform = (amount * rule.platform_fee_bps as i128 + denom - 1) / denom;
    let expected_network = (amount * rule.network_fee_bps as i128 + denom - 1) / denom;
    let expected_merchant = (amount - expected_platform - expected_network).max(0);

    let before = env.events().all().len();
    let split = client.calculate_fee_split(&merchant, &amount);

    // Event silence: the hot path must not emit a bootstrap_fallback event.
    assert_eq!(env.events().all().len(), before);
    assert_eq!(split.gross_amount, amount);
    assert_eq!(split.platform_fee_amount, expected_platform);
    assert_eq!(split.network_fee_amount, expected_network);
    assert_eq!(split.merchant_payout_amount, expected_merchant);
}

/// Regression test for issue #485: read-only rule resolution must NOT
/// emit bootstrap_fallback. Only mutating entry points should signal an
/// unconfigured deployment.
#[test]
fn read_path_does_not_emit_bootstrap_fallback() {
    let (env, client, admins, merchant) = setup();
    client.register_merchant(&admins, &merchant);

    // No merchant rule, no default rule, and MockGovernance's get_fee_config
    // always returns None — calculate_fee_split resolves to bootstrap but
    // must NOT emit bootstrap_fallback because it is a read-only path.
    let before = env.events().all().len();
    client.calculate_fee_split(&merchant, &1_000);
    assert_eq!(
        env.events().all().len(),
        before,
        "read-only calculate_fee_split must not emit bootstrap_fallback"
    );
}

#[test]
fn cancel_recovery_execute_emits_op_executed() {
    let (env, client, admins, _merchant) = setup();

    // A pending recovery is required before CancelRecovery can execute.
    let recovery_target = Address::generate(&env);
    client.initiate_recovery(&recovery_target);

    let op = Operation::CancelRecovery;
    client.schedule(&admins, &op, &DEFAULT_TIMELOCK_DELAY_SECONDS);
    env.ledger()
        .with_mut(|ledger| ledger.timestamp += DEFAULT_TIMELOCK_DELAY_SECONDS);

    let executor = Address::generate(&env);
    env.set_auths(&[]);
    client.execute(&executor, &op);

    assert_eq!(
        last_topic(&env),
        Symbol::new(&env, events::OP_EXECUTED_EVENT),
        "CancelRecovery execute must emit op_executed as its last event"
    );
}

#[test]
fn rule_updated_carries_prev_and_new() {
    let (env, client, admins, merchant) = setup();
    client.register_merchant(&admins, &merchant);

    let old_rule = SettlementRule {
        platform_fee_bps: 100,
        network_fee_bps: 20,
        settlement_delay_ledger: 0,
        auto_settle: false,
    };
    let new_rule = SettlementRule {
        platform_fee_bps: 250,
        network_fee_bps: 50,
        settlement_delay_ledger: 0,
        auto_settle: false,
    };

    // Set initial rule so the second call has a known prev.
    client.set_settlement_rule(&admins, &merchant, &old_rule);
    // Update to new_rule; the event must carry old_rule as prev.
    client.set_settlement_rule(&admins, &merchant, &new_rule);

    let events = env.events().all();
    let mut payload = None;
    for i in 0..events.len() {
        let (_contract, topics, data) = events.get(i).unwrap();
        if !topics.is_empty()
            && Symbol::from_val(&env, &topics.get(0).unwrap())
                == Symbol::new(&env, events::SETTLEMENT_RULE_UPDATED_EVENT)
        {
            payload = Some(data);
        }
    }
    let data = payload.expect("settlement_rule_updated event must have been emitted");
    let (_executor, prev, new): (Address, SettlementRule, SettlementRule) =
        TryFromVal::try_from_val(&env, &data).unwrap();
    assert_eq!(prev, old_rule);
    assert_eq!(new, new_rule);
}

#[test]
fn clear_settlement_rule_emits_only_one_event() {
    let (env, client, admins, merchant) = setup();
    client.register_merchant(&admins, &merchant);

    let rule = SettlementRule {
        platform_fee_bps: 250,
        network_fee_bps: 50,
        settlement_delay_ledger: 0,
        auto_settle: false,
    };
    client.set_settlement_rule(&admins, &merchant, &rule);

    let before = env.events().all().len();
    client.clear_settlement_rule(&admins, &merchant);
    let after = env.events().all().len();

    // Only one event emitted: SETTLEMENT_RULE_CLEARED_EVENT.
    // The bootstrap fallback event should NOT be emitted during this call.
    assert_eq!(after - before, 1);
    assert_eq!(
        last_topic(&env),
        Symbol::new(&env, events::SETTLEMENT_RULE_CLEARED_EVENT)
    );
}

// ---------------------------------------------------------------------------
// Issue #902: bootstrap_fallback fires only when resolution reaches bootstrap
// ---------------------------------------------------------------------------

/// Counts every `bootstrap_fallback` event recorded so far in `env.events()`.
fn bootstrap_fallback_count(env: &Env) -> u32 {
    let events = env.events().all();
    let topic = Symbol::new(env, events::BOOTSTRAP_FALLBACK_EVENT);
    let mut count = 0;
    for i in 0..events.len() {
        let (_contract, topics, _data) = events.get(i).unwrap();
        if !topics.is_empty() && Symbol::from_val(env, &topics.get(0).unwrap()) == topic {
            count += 1;
        }
    }
    count
}

/// The `bootstrap_fallback` event signals an unconfigured deployment, so the
/// payment hot path must emit it only when resolution truly reaches
/// `BOOTSTRAP_DEFAULT_RULE`: never under a merchant or default rule, never on
/// the read-only `calculate_fee_split`, and never as a side effect of setting
/// or clearing a rule (issue #689).
#[test]
fn bootstrap_fallback_emitted_only_when_resolution_reaches_bootstrap() {
    // `setup()` wires a governance stub with no fee config, so nothing but
    // bootstrap is configured.
    let (env, client, admins, merchant) = setup();
    client.register_merchant(&admins, &merchant);
    let reference = |byte: u8| BytesN::<32>::from_array(&env, &[byte; 32]);
    // The event log accumulates across calls, so each step asserts how many
    // events its own call added.
    let mut seen = 0;
    let mut assert_emitted = |expected: u32, step: &str| {
        let total = bootstrap_fallback_count(&env);
        assert_eq!(total - seen, expected, "{step}");
        seen = total;
    };

    // Nothing configured: the read-only path stays silent...
    client.calculate_fee_split(&merchant, &10_000);
    assert_emitted(0, "calculate_fee_split");

    // ...while the payment path emits exactly one event.
    client.store_payment_reference(&merchant, &reference(1), &10_000);
    assert_emitted(1, "store_payment_reference, no rule");

    // Setting and clearing a merchant rule while bootstrap is the fallback.
    let merchant_rule = SettlementRule {
        platform_fee_bps: 150,
        network_fee_bps: 20,
        settlement_delay_ledger: 3,
        auto_settle: false,
    };
    client.set_settlement_rule(&admins, &merchant, &merchant_rule);
    assert_emitted(0, "set_settlement_rule");

    // Merchant rule resolves: no event.
    client.store_payment_reference(&merchant, &reference(2), &10_000);
    assert_emitted(0, "store_payment_reference, merchant rule");
    client.calculate_fee_split(&merchant, &10_000);
    assert_emitted(0, "calculate_fee_split, merchant rule");

    client.clear_settlement_rule(&admins, &merchant);
    assert_emitted(0, "clear_settlement_rule");

    // Default rule resolves: no event.
    let default_rule = SettlementRule {
        platform_fee_bps: 200,
        network_fee_bps: 30,
        settlement_delay_ledger: 7,
        auto_settle: true,
    };
    client.set_default_rule(&admins, &default_rule);
    assert_emitted(0, "set_default_rule");
    client.store_payment_reference(&merchant, &reference(3), &10_000);
    assert_emitted(0, "store_payment_reference, default rule");
    client.calculate_fee_split(&merchant, &10_000);
    assert_emitted(0, "calculate_fee_split, default rule");
}

/// Issue #1105: an explicitly configured default rule carrying the bootstrap
/// values is a `Default` rule, so the payment path must not report a fallback.
#[test]
fn bootstrap_fallback_not_emitted_for_default_rule_with_bootstrap_values() {
    let (env, client, admins, merchant) = setup();
    client.register_merchant(&admins, &merchant);
    client.set_default_rule(&admins, &crate::policy::BOOTSTRAP_DEFAULT_RULE);

    let before = bootstrap_fallback_count(&env);
    client.store_payment_reference(&merchant, &BytesN::from_array(&env, &[11; 32]), &10_000);

    assert_eq!(bootstrap_fallback_count(&env), before);
}

/// Issue #1105: the same applies to a governance config with the bootstrap
/// fee values. Value equality must never masquerade as `RuleProvenance::Bootstrap`.
#[test]
fn bootstrap_fallback_not_emitted_for_governance_rule_with_bootstrap_values() {
    let (env, client, admins, merchant) = setup();
    client.register_merchant(&admins, &merchant);
    let bootstrap = crate::policy::BOOTSTRAP_DEFAULT_RULE;
    let governance = super::register_governance_with_config(
        &env,
        GovFeeConfig {
            platform_fee_bps: bootstrap.platform_fee_bps,
            network_fee_bps: bootstrap.network_fee_bps,
        },
    );
    env.as_contract(&client.address, || {
        env.storage()
            .instance()
            .set(&crate::types::DataKey::Governance, &governance);
    });

    let before = bootstrap_fallback_count(&env);
    client.store_payment_reference(&merchant, &BytesN::from_array(&env, &[12; 32]), &10_000);

    assert_eq!(bootstrap_fallback_count(&env), before);
}
