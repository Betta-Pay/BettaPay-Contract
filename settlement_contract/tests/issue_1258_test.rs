use governance_contract::{GovernanceContract, GovernanceContractClient};
use settlement_contract::{SettlementContract, SettlementContractClient, SettlementRule};
use soroban_sdk::testutils::{Address as _, Ledger as _};
use soroban_sdk::{Address, BytesN, Env};

fn setup_settlement() -> (
    Env,
    SettlementContractClient<'static>,
    soroban_sdk::Vec<Address>,
    Address,
) {
    let env = Env::default();
    env.mock_all_auths();

    let gov_id = env.register_contract(None, GovernanceContract);
    let gov_client = GovernanceContractClient::new(&env, &gov_id);
    let gov_admin = Address::generate(&env);
    gov_client.init(&soroban_sdk::vec![&env, gov_admin], &1);

    let contract_id = env.register_contract(None, SettlementContract);
    let client = SettlementContractClient::new(&env, &contract_id);
    let admins = soroban_sdk::vec![&env, Address::generate(&env)];
    let deployer = Address::generate(&env);
    let recovery = Address::generate(&env);
    client.init(&deployer, &admins, &1, &gov_id, &recovery);

    let merchant = Address::generate(&env);
    client.register_merchant(&admins, &merchant);
    (env, client, admins, merchant)
}

#[test]
fn settlement_delay_and_duplicate_reference_rejection() {
    let (env, client, admins, merchant) = setup_settlement();

    let rule = SettlementRule {
        platform_fee_bps: 100,
        network_fee_bps: 50,
        settlement_delay_ledger: 10,
        auto_settle: true,
    };
    client.set_settlement_rule(&admins, &merchant, &rule);

    let reference = BytesN::<32>::from_array(&env, &[9u8; 32]);
    env.ledger().with_mut(|l| l.sequence_number = 1000);
    client.store_payment_reference(&merchant, &reference, &10_000);

    let record = client
        .get_payment_reference(&merchant, &reference, &soroban_sdk::vec![&env])
        .unwrap();
    assert!(1009 < record.ledger + record.settlement_delay_ledger);
    assert!(1010 >= record.ledger + record.settlement_delay_ledger);

    assert!(client
        .try_store_payment_reference(&merchant, &reference, &10_000)
        .is_err());

    client.prune_payment(&admins, &merchant, &reference);
    assert!(client
        .get_payment_reference(&merchant, &reference, &soroban_sdk::vec![&env])
        .is_none());
}
