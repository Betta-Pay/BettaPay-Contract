use bettapay_common::constants::MAX_FEE_BPS;
use governance_contract::{FeeConfig, GovernanceContract, GovernanceContractClient};
use settlement_contract::{
    SettlementContract, SettlementContractClient, SettlementError, SettlementRule,
};
use soroban_sdk::testutils::Address as _;
use soroban_sdk::{Address, Env, Symbol};

#[test]
fn validate_fee_against_governance_bypass_and_ceiling() {
    let env = Env::default();
    env.mock_all_auths();

    let gov_id = env.register_contract(None, GovernanceContract);
    let gov_client = GovernanceContractClient::new(&env, &gov_id);
    let gov_admins = soroban_sdk::vec![&env, Address::generate(&env)];
    gov_client.init(&gov_admins, &1);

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

    gov_client.set_fee_config(
        &gov_admins,
        &FeeConfig {
            platform_fee_bps: 300,
            network_fee_bps: 300,
        },
    );
    gov_client.set_system_param(&gov_admins, &Symbol::new(&env, "bypass_gov_fees"), &0i128);

    let above_gov_rule = SettlementRule {
        platform_fee_bps: 600,
        network_fee_bps: 600,
        settlement_delay_ledger: 0,
        auto_settle: false,
    };

    let res_blocked = client.try_set_default_rule(&admins, &above_gov_rule);
    assert_eq!(
        res_blocked.unwrap_err().unwrap(),
        SettlementError::FeeExceedsGovernanceConfig.into()
    );

    gov_client.set_system_param(&gov_admins, &Symbol::new(&env, "bypass_gov_fees"), &1i128);
    client.set_default_rule(&admins, &above_gov_rule);
    assert_eq!(client.get_default_rule(), Some(above_gov_rule));

    let above_max_rule = SettlementRule {
        platform_fee_bps: MAX_FEE_BPS + 1,
        network_fee_bps: 100,
        settlement_delay_ledger: 0,
        auto_settle: false,
    };
    let res_ceiling = client.try_set_default_rule(&admins, &above_max_rule);
    assert_eq!(
        res_ceiling.unwrap_err().unwrap(),
        SettlementError::InvalidFeeBps.into()
    );
}
