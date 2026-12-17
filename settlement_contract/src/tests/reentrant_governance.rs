//! A malicious governance contract used to test init-reentrancy guard (#566).
//!
//! When its `get_fee_config` is invoked (during settlement's `validate_governance`
//! call inside `init`), it attempts to reenter `init` on the settlement contract.

use crate::*;
use soroban_sdk::testutils::Address as _;
use soroban_sdk::{contract, contractimpl, symbol_short, Address, Env, Symbol, Vec};

const TARGET_KEY: Symbol = symbol_short!("target");

/// Stores the settlement contract address in this governance's instance
/// storage so `get_fee_config` can reenter it.
pub fn stash_target(env: &Env, target: &Address) {
    env.storage().instance().set(&TARGET_KEY, target);
}

#[contract]
pub struct ReentrantGovernance;

#[contractimpl]
impl ReentrantGovernance {
    pub fn get_fee_config(env: Env) -> Option<GovFeeConfig> {
        let settlement: Address = env.storage().instance().get(&TARGET_KEY).unwrap();

        let client = SettlementContractClient::new(&env, &settlement);
        // This must panic with AlreadyInitialized because the init-in-progress
        // marker is already set by the first (outer) init call.
        let deployer = Address::generate(&env);
        client.init(
            &deployer,
            &Vec::new(&env),
            &0,
            &settlement,
            &Address::generate(&env),
        );
        None
    }
}

#[test]
fn reentrant_governance_init_fails_without_partial_state() {
    let env = Env::default();
    env.mock_all_auths();

    let settlement_id = env.register_contract(None, crate::SettlementContract);
    let gov_id = env.register_contract(None, ReentrantGovernance);

    env.as_contract(&gov_id, || {
        stash_target(&env, &settlement_id);
    });

    let client = SettlementContractClient::new(&env, &settlement_id);
    let deployer = Address::generate(&env);
    let admin = Address::generate(&env);
    let admins = soroban_sdk::vec![&env, admin];
    let recovery = Address::generate(&env);

    let res = client.try_init(&deployer, &admins, &1u32, &gov_id, &recovery);
    assert!(res.is_err(), "reentrant governance call must be rejected");

    let initialized = env.as_contract(&settlement_id, || {
        env.storage().instance().has(&DataKey::InitInProgress)
    });
    assert!(
        !initialized,
        "failed reentrant init must not leave InitInProgress marker"
    );
}
