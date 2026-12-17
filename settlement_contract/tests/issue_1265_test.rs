use governance_contract::{GovernanceContract, GovernanceContractClient};
use settlement_contract::policy::BOOTSTRAP_DEFAULT_RULE;
use settlement_contract::{
    RuleProvenance, SettlementContract, SettlementContractClient, SettlementRule,
};
use soroban_sdk::testutils::Address as _;
use soroban_sdk::{Address, Env};

fn rule(platform_fee_bps: u32, network_fee_bps: u32) -> SettlementRule {
    SettlementRule {
        platform_fee_bps,
        network_fee_bps,
        settlement_delay_ledger: 0,
        auto_settle: false,
    }
}

#[test]
fn clearing_merchant_rule_falls_back_through_provenance_tiers() {
    let env = Env::default();
    env.mock_all_auths();

    let gov_id = env.register_contract(None, GovernanceContract);
    let gov_client = GovernanceContractClient::new(&env, &gov_id);
    gov_client.init(&soroban_sdk::vec![&env, Address::generate(&env)], &1);

    let contract_id = env.register_contract(None, SettlementContract);
    let client = SettlementContractClient::new(&env, &contract_id);
    let admins = soroban_sdk::vec![&env, Address::generate(&env)];
    client.init(
        &Address::generate(&env),
        &admins,
        &1,
        &gov_id,
        &Address::generate(&env),
    );

    let merchant = Address::generate(&env);
    client.register_merchant(&admins, &merchant);

    // 1. Bootstrap fallback
    let bootstrap_eff = client.get_rule_provenance(&merchant);
    assert_eq!(bootstrap_eff.provenance, RuleProvenance::Bootstrap);
    assert_eq!(bootstrap_eff.rule, BOOTSTRAP_DEFAULT_RULE);

    // 2. Default rule tier
    let default_rule = rule(300, 30);
    client.set_default_rule(&admins, &default_rule);
    let default_eff = client.get_rule_provenance(&merchant);
    assert_eq!(default_eff.provenance, RuleProvenance::Default);
    assert_eq!(default_eff.rule, default_rule);

    // 3. Merchant-specific override tier
    let merchant_rule = rule(150, 15);
    client.set_settlement_rule(&admins, &merchant, &merchant_rule);
    let merchant_eff = client.get_rule_provenance(&merchant);
    assert_eq!(merchant_eff.provenance, RuleProvenance::Merchant);
    assert_eq!(merchant_eff.rule, merchant_rule);

    // 4. Clearing merchant rule falls back to default rule
    client.clear_settlement_rule(&admins, &merchant);
    let fallback_eff = client.get_rule_provenance(&merchant);
    assert_eq!(fallback_eff.provenance, RuleProvenance::Default);
    assert_eq!(fallback_eff.rule, default_rule);
}
