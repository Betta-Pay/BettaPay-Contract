use governance_contract::{GovernanceContract, GovernanceContractClient};
use settlement_contract::{SettlementContract, SettlementContractClient};
use soroban_sdk::testutils::Address as _;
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
fn prune_payments_leaves_remaining_intact_and_decrements_count() {
    let (env, client, admins, merchant) = setup_settlement();
    let merchant_signers = soroban_sdk::vec![&env, merchant.clone()];

    let ref1 = BytesN::from_array(&env, &[11; 32]);
    let ref2 = BytesN::from_array(&env, &[12; 32]);
    let ref3 = BytesN::from_array(&env, &[13; 32]);

    client.store_payment_reference(&merchant, &ref1, &1_000);
    client.store_payment_reference(&merchant, &ref2, &2_000);
    client.store_payment_reference(&merchant, &ref3, &3_000);
    assert_eq!(client.get_payment_count(&merchant, &merchant_signers), 3);

    let to_prune = soroban_sdk::vec![&env, ref1.clone(), ref2.clone()];
    let removed = client.prune_payments(&admins, &merchant, &to_prune);
    assert_eq!(removed, 2);
    assert_eq!(client.get_payment_count(&merchant, &merchant_signers), 1);

    assert!(client
        .get_payment_reference(&merchant, &ref1, &merchant_signers)
        .is_none());
    assert!(client
        .get_payment_reference(&merchant, &ref3, &merchant_signers)
        .is_some());
}
