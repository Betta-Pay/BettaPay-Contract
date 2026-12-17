//! Cross-contract error-code conformity test for issue #517.
//!
//! Governance and settlement error codes used to be numbered independently,
//! so the same code could mean different things in each contract (e.g. code
//! 12 was `AlreadyPaused` in governance but `InvalidPaymentReference` in
//! settlement). Both enums now derive their discriminants from
//! `bettapay_common::error_codes`, and each contract's own module has a
//! `const _: ()` block asserting its enum matches the registry. This test
//! adds the piece those per-crate checks can't: proof that the two full
//! error tables, read together, never disagree about what a code means.

use crate::errors::SettlementError;
use alloc::string::ToString;
use governance_contract::GovernanceError;

use crate::*;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use soroban_sdk::testutils::Address as _;
use soroban_sdk::{Address, BytesN, Env};

use super::setup;

fn governance_codes() -> [(&'static str, u32); 19] {
    [
        (
            "AlreadyInitialized",
            GovernanceError::AlreadyInitialized as u32,
        ),
        ("NotInitialized", GovernanceError::NotInitialized as u32),
        ("Unauthorized", GovernanceError::Unauthorized as u32),
        ("InvalidFeeBps", GovernanceError::InvalidFeeBps as u32),
        ("Paused", GovernanceError::Paused as u32),
        ("InvalidAdmin", GovernanceError::InvalidAdmin as u32),
        (
            "InvalidRecoveryAddress",
            GovernanceError::InvalidRecoveryAddress as u32,
        ),
        (
            "RecoveryNotPending",
            GovernanceError::RecoveryNotPending as u32,
        ),
        (
            "RecoveryDelayActive",
            GovernanceError::RecoveryDelayActive as u32,
        ),
        (
            "InvalidWasmInterface",
            GovernanceError::InvalidWasmInterface as u32,
        ),
        ("InvalidThreshold", GovernanceError::InvalidThreshold as u32),
        (
            "RecoveryAlreadyPending",
            GovernanceError::RecoveryAlreadyPending as u32,
        ),
        ("AlreadyPaused", GovernanceError::AlreadyPaused as u32),
        ("AlreadyUnpaused", GovernanceError::AlreadyUnpaused as u32),
        ("AnchorMissing", GovernanceError::AnchorMissing as u32),
        (
            "InvalidParamValue",
            GovernanceError::InvalidParamValue as u32,
        ),
        ("InvalidAnchor", GovernanceError::InvalidAnchor as u32),
        ("SameAdmin", GovernanceError::SameAdmin as u32),
        (
            "ExecutionDelayTooLong",
            GovernanceError::ExecutionDelayTooLong as u32,
        ),
    ]
}

fn settlement_codes() -> [(&'static str, u32); 38] {
    [
        (
            "AlreadyInitialized",
            SettlementError::AlreadyInitialized as u32,
        ),
        ("NotInitialized", SettlementError::NotInitialized as u32),
        ("Unauthorized", SettlementError::Unauthorized as u32),
        ("InvalidFeeBps", SettlementError::InvalidFeeBps as u32),
        ("Paused", SettlementError::Paused as u32),
        ("InvalidAdmin", SettlementError::InvalidAdmin as u32),
        (
            "InvalidRecoveryAddress",
            SettlementError::InvalidRecoveryAddress as u32,
        ),
        (
            "RecoveryNotPending",
            SettlementError::RecoveryNotPending as u32,
        ),
        (
            "RecoveryDelayActive",
            SettlementError::RecoveryDelayActive as u32,
        ),
        (
            "ExecutionNotReady",
            SettlementError::ExecutionNotReady as u32,
        ),
        (
            "OperationNotScheduled",
            SettlementError::OperationNotScheduled as u32,
        ),
        (
            "OperationAlreadyScheduled",
            SettlementError::OperationAlreadyScheduled as u32,
        ),
        (
            "InvalidWasmInterface",
            SettlementError::InvalidWasmInterface as u32,
        ),
        ("InvalidThreshold", SettlementError::InvalidThreshold as u32),
        (
            "RecoveryAlreadyPending",
            SettlementError::RecoveryAlreadyPending as u32,
        ),
        ("AlreadyPaused", SettlementError::AlreadyPaused as u32),
        ("AlreadyUnpaused", SettlementError::AlreadyUnpaused as u32),
        ("SameAdmin", SettlementError::SameAdmin as u32),
        ("MerchantExists", SettlementError::MerchantExists as u32),
        ("MerchantMissing", SettlementError::MerchantMissing as u32),
        (
            "DuplicatePaymentReference",
            SettlementError::DuplicatePaymentReference as u32,
        ),
        (
            "MerchantRuleNotSet",
            SettlementError::MerchantRuleNotSet as u32,
        ),
        ("ZeroAddress", SettlementError::ZeroAddress as u32),
        (
            "InvalidPaymentReference",
            SettlementError::InvalidPaymentReference as u32,
        ),
        (
            "InvalidSettlementDelay",
            SettlementError::InvalidSettlementDelay as u32,
        ),
        (
            "InvalidGovernance",
            SettlementError::InvalidGovernance as u32,
        ),
        ("AmountOverflow", SettlementError::AmountOverflow as u32),
        (
            "GovernanceCallFailed",
            SettlementError::GovernanceCallFailed as u32,
        ),
        (
            "FeeExceedsGovernanceConfig",
            SettlementError::FeeExceedsGovernanceConfig as u32,
        ),
        ("AmountTooSmall", SettlementError::AmountTooSmall as u32),
        ("BatchTooLarge", SettlementError::BatchTooLarge as u32),
        ("PaymentOrphaned", SettlementError::PaymentOrphaned as u32),
        (
            "OperationHashCollision",
            SettlementError::OperationHashCollision as u32,
        ),
        ("AdminSetEmpty", SettlementError::AdminSetEmpty as u32),
        ("PayloadTooLarge", SettlementError::PayloadTooLarge as u32),
        (
            "ExecutionDelayTooLong",
            SettlementError::ExecutionDelayTooLong as u32,
        ),
        (
            "InvalidPauseReason",
            SettlementError::InvalidPauseReason as u32,
        ),
        (
            "MaxPaymentsReached",
            SettlementError::MaxPaymentsReached as u32,
        ),
    ]
}

#[test]
fn shared_registry_codes_are_identical_in_both_contracts() {
    for &(name, code) in bettapay_common::error_codes::SHARED_CODES {
        // Settlement implements every shared concept, so it must carry every
        // shared code. Governance only carries the shared codes for features it
        // actually exposes (e.g. it has no scheduled-operation timelock, so it
        // intentionally omits the `ExecutionNotReady` family); any shared code
        // governance *does* declare must still match the registry.
        let settle = settlement_codes()
            .into_iter()
            .find(|&(n, _)| n == name)
            .unwrap_or_else(|| panic!("settlement_contract has no `{name}` variant"));
        assert_eq!(
            settle.1, code,
            "settlement `{name}` drifted from the registry"
        );
        if let Some((_gov_name, gov_code)) =
            governance_codes().into_iter().find(|&(n, _)| n == name)
        {
            assert_eq!(
                gov_code, code,
                "governance `{name}` drifted from the registry"
            );
        }
    }
}

#[test]
fn governance_and_settlement_error_codes_never_collide() {
    for &(gov_name, gov_code) in governance_codes().iter() {
        for &(settle_name, settle_code) in settlement_codes().iter() {
            if gov_code == settle_code {
                assert_eq!(
                    gov_name, settle_name,
                    "code {gov_code} means `{gov_name}` in governance_contract but \
                     `{settle_name}` in settlement_contract",
                );
            }
        }
    }
}

fn registry_section<'a>(markdown: &'a str, heading: &str) -> &'a str {
    let section_marker = format!("## {heading}");
    let start = markdown
        .find(&section_marker)
        .unwrap_or_else(|| panic!("ERROR_CODE_REGISTRY.md is missing `{heading}`"));
    let tail = &markdown[start + section_marker.len()..];
    tail.split("\n## ")
        .next()
        .expect("error code registry section must contain a table")
}

fn registry_entries(markdown: &str, heading: &str) -> Vec<(String, u32)> {
    let section = registry_section(markdown, heading);
    let mut entries = Vec::new();

    for line in section.lines() {
        let columns: Vec<&str> = line
            .split('|')
            .map(str::trim)
            .filter(|column| !column.is_empty())
            .collect();
        if columns.len() < 2 || columns[0].starts_with("Code") {
            continue;
        }
        if columns[0].contains('-') || columns[1] == "—" {
            continue;
        }

        let code = columns[0]
            .parse::<u32>()
            .unwrap_or_else(|_| panic!("invalid registry code in {heading}: {}", columns[0]));
        let name = columns[1].trim_matches('`').to_string();
        entries.push((name, code));
    }

    entries
}

#[test]
fn error_code_registry_matches_contract_error_enums() {
    let markdown = include_str!("../../../docs/ERROR_CODE_REGISTRY.md");

    let mut shared = registry_entries(markdown, "Shared Error Codes (1-99)");
    shared.sort_by_key(|(_, code)| *code);
    let mut expected_shared = bettapay_common::error_codes::SHARED_CODES
        .iter()
        .map(|&(name, code)| (name.to_string(), code))
        .collect::<Vec<_>>();
    expected_shared.sort_by_key(|(_, code)| *code);
    assert_eq!(
        shared, expected_shared,
        "docs/ERROR_CODE_REGISTRY.md shared entries drifted"
    );

    let mut governance = registry_entries(markdown, "Governance Contract Errors (200-299)");
    governance.sort_by_key(|(_, code)| *code);
    let mut expected_governance = governance_codes()
        .into_iter()
        .filter(|&(_, code)| code >= 200)
        .map(|(name, code)| (name.to_string(), code))
        .collect::<Vec<_>>();
    expected_governance.sort_by_key(|(_, code)| *code);
    assert_eq!(
        governance, expected_governance,
        "docs/ERROR_CODE_REGISTRY.md governance entries drifted"
    );

    let mut settlement = registry_entries(markdown, "Settlement Contract Errors (300-399)");
    settlement.sort_by_key(|(_, code)| *code);
    let mut expected_settlement = settlement_codes()
        .into_iter()
        .filter(|&(_, code)| code >= 300)
        .map(|(name, code)| (name.to_string(), code))
        .collect::<Vec<_>>();
    expected_settlement.sort_by_key(|(_, code)| *code);
    assert_eq!(
        settlement, expected_settlement,
        "docs/ERROR_CODE_REGISTRY.md settlement entries drifted"
    );
}

// ---------------------------------------------------------------------------
// Zero-reference rejection (issue: Add all-zero reference rejection test)
// ---------------------------------------------------------------------------

/// An all-zero 32-byte reference is reserved and must be rejected with
/// `InvalidPaymentReference`. A non-zero reference must succeed.
#[test]
fn zero_ref_store_fails_invalid_payment_reference() {
    let (env, client, admins, merchant) = setup();
    client.register_merchant(&admins, &merchant);

    let zero_ref = BytesN::from_array(&env, &[0u8; 32]);
    let result = client.try_store_payment_reference(&merchant, &zero_ref, &1_000);
    assert!(
        matches!(
            result,
            Err(Ok(e)) if e == soroban_sdk::Error::from_contract_error(307)
        ),
        "all-zero reference must fail with InvalidPaymentReference (307)"
    );

    let nonzero_ref = BytesN::from_array(&env, &[1u8; 32]);
    client.store_payment_reference(&merchant, &nonzero_ref, &1_000);
}

// ---------------------------------------------------------------------------
// Batch-too-large boundary (issue: Add batch-too-large boundary test at 100 vs 101)
// ---------------------------------------------------------------------------

/// Exactly 100 refs is within the cap and must succeed; 101 must fail with
/// `BatchTooLarge`.
#[test]
fn batch_at_cap_succeeds_and_above_cap_fails() {
    let (env, client, admins, merchant) = setup();
    client.register_merchant(&admins, &merchant);

    // Build 100 distinct refs and store them.
    let mut refs_100 = soroban_sdk::Vec::new(&env);
    for i in 0u8..100 {
        let mut bytes = [0u8; 32];
        bytes[31] = i;
        bytes[0] = 1; // ensure non-zero
        let reference = BytesN::from_array(&env, &bytes);
        client.store_payment_reference(&merchant, &reference, &1_000);
        refs_100.push_back(reference);
    }

    // 100 refs — must succeed.
    client.get_payments(&merchant, &refs_100, &0, &soroban_sdk::vec![&env]);

    // Build a 101-element vec by duplicating the last entry (get_payments
    // accepts duplicates; we only need to exceed the batch cap).
    let extra = refs_100.get(0).unwrap();
    let mut refs_101 = refs_100.clone();
    refs_101.push_back(extra);

    let result = client.try_get_payments(&merchant, &refs_101, &0, &soroban_sdk::vec![&env]);
    assert!(
        matches!(
            result,
            Err(Ok(e)) if e == soroban_sdk::Error::from_contract_error(314)
        ),
        "101-element batch must fail with BatchTooLarge (314)"
    );
}

// ---------------------------------------------------------------------------
// MIN_PAYMENT_AMOUNT dust boundary (issue #787)
// ---------------------------------------------------------------------------

/// Amount 99 is one stroop below the dust floor and must fail with
/// `AmountTooSmall` (313); amount 100 is exactly at the floor and must
/// succeed.  Pins `MIN_PAYMENT_AMOUNT == 100` at this boundary so any
/// accidental change to the constant is caught immediately.
#[test]
fn min_payment_boundary_99_fails_100_succeeds() {
    let (env, client, admins, merchant) = setup();
    client.register_merchant(&admins, &merchant);

    let reference_99 = BytesN::from_array(&env, &{
        let mut b = [0u8; 32];
        b[0] = 0x99;
        b
    });
    let result_99 = client.try_store_payment_reference(&merchant, &reference_99, &99i128);
    assert!(
        matches!(
            result_99,
            Err(Ok(e)) if e == soroban_sdk::Error::from_contract_error(313)
        ),
        "amount 99 must fail with AmountTooSmall (313)"
    );

    let reference_100 = BytesN::from_array(&env, &{
        let mut b = [0u8; 32];
        b[0] = 0xaa;
        b
    });
    client.store_payment_reference(&merchant, &reference_100, &100i128);
}

// ---------------------------------------------------------------------------
// Duplicate payment reference scoped to merchant (issue: Add duplicate
// payment reference test per merchant isolation)
// ---------------------------------------------------------------------------

/// Payment reference uniqueness is scoped per merchant: the same reference
/// reused by a different merchant must succeed, while reusing it twice under
/// the same merchant must fail with `DuplicatePaymentReference`.
#[test]
fn duplicate_reference_scoped_to_merchant() {
    let (env, client, admins, merchant_a) = setup();
    client.register_merchant(&admins, &merchant_a);

    let merchant_b = Address::generate(&env);
    client.register_merchant(&admins, &merchant_b);

    let reference = BytesN::from_array(&env, &[9u8; 32]);

    client.store_payment_reference(&merchant_a, &reference, &1_000);

    // Same reference, different merchant — must succeed.
    client.store_payment_reference(&merchant_b, &reference, &1_000);

    // Same reference, same merchant again — must fail.
    let result = client.try_store_payment_reference(&merchant_a, &reference, &1_000);
    assert!(
        matches!(
            result,
            Err(Ok(e)) if e == soroban_sdk::Error::from_contract_error(303)
        ),
        "reusing a reference under the same merchant must fail with DuplicatePaymentReference (303)"
    );
}

#[test]
fn contract_specific_codes_stay_in_their_reserved_range() {
    bettapay_common::error_codes::assert_no_code_collisions(
        &governance_codes(),
        bettapay_common::error_codes::GOVERNANCE_RANGE_START,
    );
    bettapay_common::error_codes::assert_no_code_collisions(
        &settlement_codes(),
        bettapay_common::error_codes::SETTLEMENT_RANGE_START,
    );

    // Enumerate codes and flag gaps (Issue #881):
    // Unassigned historical gaps at 301 and 305 are identified and asserted.
    let settle_gaps = bettapay_common::error_codes::find_code_gaps(
        &settlement_codes(),
        bettapay_common::error_codes::SETTLEMENT_RANGE_START,
    );
    assert_eq!(
        settle_gaps,
        alloc::vec![301, 305],
        "settlement contract codes must have exactly the documented historical gaps at 301 and 305"
    );

    // Governance codes have no gaps in their active range (200..=201)
    let gov_gaps = bettapay_common::error_codes::find_code_gaps(
        &governance_codes(),
        bettapay_common::error_codes::GOVERNANCE_RANGE_START,
    );
    assert!(
        gov_gaps.is_empty(),
        "governance contract codes should have no gaps in their active range"
    );
}

// ---------------------------------------------------------------------------
// State-bloat benchmark: 1000 sequential payments (issue #773)
// ---------------------------------------------------------------------------

/// Stores 1000 sequential payment references for one merchant and reports the
/// ledger footprint. Benchmark only — no production change.
///
/// The test asserts the run completes without trapping; the stored count and
/// the host budget footprint are reported so rent/state-growth cost of mass
/// payment creation stays visible.
#[test]
fn bloat_bench_stores_1000_sequential_payments() {
    let (env, client, admins, merchant) = setup();
    client.register_merchant(&admins, &merchant);

    for i in 0..1000u32 {
        let mut bytes = [0u8; 32];
        bytes[0] = 1; // guarantee non-zero reference
        bytes[28..32].copy_from_slice(&i.to_be_bytes());
        let reference = BytesN::from_array(&env, &bytes);
        client.store_payment_reference(&merchant, &reference, &1_000);
    }

    // Spot-check first and last records resolve within the merchant namespace.
    let mut first_bytes = [0u8; 32];
    first_bytes[0] = 1;
    first_bytes[28..32].copy_from_slice(&0u32.to_be_bytes());
    let first_ref = BytesN::from_array(&env, &first_bytes);
    let mut last_bytes = [0u8; 32];
    last_bytes[0] = 1;
    last_bytes[28..32].copy_from_slice(&999u32.to_be_bytes());
    let last_ref = BytesN::from_array(&env, &last_bytes);
    let empty_signers = soroban_sdk::Vec::new(&env);
    assert!(client
        .get_payment_reference(&merchant, &first_ref, &empty_signers)
        .is_some());
    assert!(client
        .get_payment_reference(&merchant, &last_ref, &empty_signers)
        .is_some());

    // Report the ledger footprint: 1000 persistent `Payment` entries now live
    // under this merchant. `env.budget().print()` emits the host budget
    // consumption (CPU/memory, entry/ledger footprint) to test output for
    // rent-cost inspection; reaching this line proves no trap occurred.
    env.budget().print();
}

// ---------------------------------------------------------------------------
// Gas snapshot: store_payment_reference baseline (issue #801)
// ---------------------------------------------------------------------------

/// Gas snapshot test for `store_payment_reference` with a local merchant rule.
///
/// Records the host resource consumption (CPU instructions and memory bytes)
/// for storing a payment reference under a local rule to establish a baseline
/// and guard against silent gas regressions.
#[test]
fn store_payment_gas_snapshot() {
    let (env, client, admins, merchant) = setup();
    client.register_merchant(&admins, &merchant);

    let rule = SettlementRule {
        platform_fee_bps: 100,
        network_fee_bps: 50,
        settlement_delay_ledger: 10,
        auto_settle: true,
    };
    client.set_settlement_rule(&admins, &merchant, &rule);

    let reference = BytesN::from_array(&env, &[7u8; 32]);
    let amount = 10_000i128;

    env.budget().reset_unlimited();

    client.store_payment_reference(&merchant, &reference, &amount);

    let cpu = env.budget().cpu_instruction_cost();
    let mem = env.budget().memory_bytes_cost();

    env.budget().print();

    assert!(cpu > 0, "CPU instruction count must be positive");
    assert!(mem > 0, "Memory byte count must be positive");
    assert!(
        cpu < 1_500_000,
        "CPU instructions ({cpu}) exceeded baseline bound"
    );
    assert!(
        mem < 300_000,
        "Memory bytes ({mem}) exceeded baseline bound"
    );
}

// ---------------------------------------------------------------------------
// Batch payment pruning (issue #983)
// ---------------------------------------------------------------------------

fn payment_ref(env: &Env, i: u8) -> BytesN<32> {
    let mut bytes = [0u8; 32];
    bytes[0] = 1;
    bytes[31] = i;
    BytesN::from_array(env, &bytes)
}

/// `prune_payments` removes every stored reference, skips missing and
/// repeated ones without failing, leaves other references untouched, emits one
/// summary event carrying the removed count, and can be retried safely.
#[test]
fn prune_payments_removes_present_refs_and_ignores_missing() {
    use soroban_sdk::testutils::Events;
    use soroban_sdk::{FromVal, Symbol};

    let (env, client, admins, merchant) = setup();
    client.register_merchant(&admins, &merchant);

    let kept = payment_ref(&env, 3);
    let (r0, r1, r2) = (
        payment_ref(&env, 0),
        payment_ref(&env, 1),
        payment_ref(&env, 2),
    );
    for r in [&r0, &r1, &r2, &kept] {
        client.store_payment_reference(&merchant, r, &1_000);
    }

    let missing = payment_ref(&env, 99);
    let refs = soroban_sdk::vec![
        &env,
        r0.clone(),
        missing,
        r1.clone(),
        r2.clone(),
        r0.clone()
    ];
    let removed = client.prune_payments(&admins, &merchant, &refs);
    assert_eq!(removed, 3);

    let none = soroban_sdk::vec![&env];
    for r in [&r0, &r1, &r2] {
        assert!(client.get_payment_reference(&merchant, r, &none).is_none());
    }
    assert!(client
        .get_payment_reference(&merchant, &kept, &none)
        .is_some());

    let (_, topics, _) = env.events().all().last().unwrap();
    assert_eq!(
        Symbol::from_val(&env, &topics.get(0).unwrap()),
        Symbol::new(&env, bettapay_common::events::PAYMENTS_PRUNED_EVENT)
    );

    // Retrying the same batch is a no-op rather than an error.
    assert_eq!(client.prune_payments(&admins, &merchant, &refs), 0);
}

/// A batch above `MAX_PAYMENTS_BATCH` is rejected with `BatchTooLarge`.
#[test]
fn prune_payments_rejects_oversized_batch() {
    let (env, client, admins, merchant) = setup();
    client.register_merchant(&admins, &merchant);

    let mut refs = soroban_sdk::Vec::new(&env);
    for _ in 0..=MAX_PAYMENTS_BATCH {
        refs.push_back(payment_ref(&env, 1));
    }
    assert!(matches!(
        client.try_prune_payments(&admins, &merchant, &refs),
        Err(Ok(e)) if e == soroban_sdk::Error::from_contract_error(
            SettlementError::BatchTooLarge as u32
        )
    ));
}

/// A no-op batch prune (empty `refs`, or refs that are all missing) must emit
/// nothing, matching `prune_payment`'s silent missing-record path so indexers
/// never observe an empty prune event.
#[test]
fn prune_payments_no_op_batch_emits_no_event() {
    use soroban_sdk::testutils::Events;

    let (env, client, admins, merchant) = setup();
    client.register_merchant(&admins, &merchant);

    // Empty batch.
    let empty = soroban_sdk::vec![&env];
    let before = env.events().all().len();
    assert_eq!(client.prune_payments(&admins, &merchant, &empty), 0);
    assert_eq!(
        env.events().all().len(),
        before,
        "an empty batch must not emit a payments_pruned event"
    );

    // Non-empty batch, none of which are stored.
    let missing = soroban_sdk::vec![&env, payment_ref(&env, 98), payment_ref(&env, 99)];
    let before = env.events().all().len();
    assert_eq!(client.prune_payments(&admins, &merchant, &missing), 0);
    assert_eq!(
        env.events().all().len(),
        before,
        "an all-missing batch must not emit a payments_pruned event"
    );
}

/// `prune_payments` is a state-mutating admin action and must check the pause
/// guard before signer authorization, just like `prune_payment`, so no batch
/// deletion is possible while paused.
#[test]
fn prune_payments_is_blocked_while_paused() {
    use soroban_sdk::testutils::Events;

    let (env, client, admins, merchant) = setup();
    client.register_merchant(&admins, &merchant);

    let reference = payment_ref(&env, 77);
    client.store_payment_reference(&merchant, &reference, &1_000);
    let refs = soroban_sdk::vec![&env, reference.clone()];
    let no_signers = soroban_sdk::vec![&env];

    client.pause(&admins, &0);
    let events_before = env.events().all().len();

    // Paused takes precedence over auth: an empty signer set would otherwise
    // fail with Unauthorized, so Paused proves the guard runs first.
    let no_auth = client.try_prune_payments(&no_signers, &merchant, &refs);
    assert_eq!(
        no_auth.err(),
        Some(Ok(SettlementError::Paused.into())),
        "the pause check must run before verify_admin_auth"
    );

    let paused = client.try_prune_payments(&admins, &merchant, &refs);
    assert_eq!(paused.err(), Some(Ok(SettlementError::Paused.into())));
    assert_eq!(
        env.events().all().len(),
        events_before,
        "a rejected paused prune must not emit an event"
    );
    assert!(
        client
            .get_payment_reference(&merchant, &reference, &no_signers)
            .is_some(),
        "a blocked prune must not remove the payment record"
    );

    client.unpause(&admins);
    assert_eq!(client.prune_payments(&admins, &merchant, &refs), 1);
    assert!(client
        .get_payment_reference(&merchant, &reference, &no_signers)
        .is_none());
}

// ---------------------------------------------------------------------------
// Singular payment pruning pause guard (issue #889)
// ---------------------------------------------------------------------------

/// `prune_payment` is a state-mutating admin action and must be rejected with
/// `Paused` while the contract is paused. Unpausing must make the same call
/// succeed and actually remove the stored record. This is the regression
/// contract for the pause guard: deleting the guard makes the paused call
/// succeed and this test fail.
#[test]
fn prune_payment_is_blocked_while_paused_and_succeeds_after_unpause() {
    use soroban_sdk::testutils::Events;

    let (env, client, admins, merchant) = setup();
    client.register_merchant(&admins, &merchant);

    let reference = payment_ref(&env, 42);
    client.store_payment_reference(&merchant, &reference, &1_000);
    let no_signers = soroban_sdk::vec![&env];
    assert!(
        client
            .get_payment_reference(&merchant, &reference, &no_signers)
            .is_some(),
        "the payment record must exist before pruning"
    );

    client.pause(&admins, &0);
    let events_before_prune = env.events().all().len();
    let paused = client.try_prune_payment(&no_signers, &merchant, &reference);
    assert_eq!(
        paused.err(),
        Some(Ok(SettlementError::Paused.into())),
        "Paused must take precedence over authorization while the contract is paused"
    );
    assert_eq!(
        env.events().all().len(),
        events_before_prune,
        "a rejected paused prune must not emit an event"
    );
    assert!(
        client
            .get_payment_reference(&merchant, &reference, &no_signers)
            .is_some(),
        "a blocked prune must not remove the payment record"
    );

    client.unpause(&admins);
    client.prune_payment(&admins, &merchant, &reference);
    assert!(
        client
            .get_payment_reference(&merchant, &reference, &no_signers)
            .is_none(),
        "an unpaused prune must remove the payment record"
    );
}

#[test]
fn compute_fee_split_conserves_remainder_for_odd_amounts() {
    let (_env, client, admins, merchant) = setup();
    client.register_merchant(&admins, &merchant);
    client.set_settlement_rule(
        &admins,
        &merchant,
        &SettlementRule {
            platform_fee_bps: 333,
            network_fee_bps: 177,
            settlement_delay_ledger: 1,
            auto_settle: true,
        },
    );

    for amount in [1i128, 3, 7, 99, 10_001] {
        let split = client.calculate_fee_split(&merchant, &amount);
        assert_eq!(split.gross_amount, amount);
        assert_eq!(
            split.platform_fee + split.network_fee + split.merchant_amount,
            amount,
            "fee split must conserve total for amount {amount}"
        );
    }
}
