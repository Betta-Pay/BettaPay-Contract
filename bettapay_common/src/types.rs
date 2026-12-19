//! Shared contract types used by more than one contract or by
//! `bettapay_common`'s own event builders.
//!
//! `Bps` and `SettlementRule` were originally defined in
//! `settlement_contract`; they live here so the shared event helpers in
//! [`crate::events`] can take a typed `SettlementRule` payload instead of a
//! hand-rolled tuple. `settlement_contract` re-exports them from its own
//! `types` module, so nothing downstream needs to change its import paths.
//! Governance's `FeeConfig` is also defined here and re-exported by
//! `governance_contract` to keep its cross-contract encoding stable.

use soroban_sdk::contracttype;

use crate::constants::BPS_DENOMINATOR;

/// A type-safe wrapper around basis points (`u32`).
///
/// Provides explicit conversion methods and fee arithmetic helpers to prevent
/// ad-hoc inline casting (`as i128`) and potential truncation or calculation errors.
///
/// # Examples
///
/// ```
/// use bettapay_common::types::Bps;
///
/// let fee_rate = Bps::new(250); // 2.5% (250 basis points)
/// assert_eq!(fee_rate.value(), 250);
/// assert_eq!(fee_rate.as_i128(), 250i128);
///
/// // Calculate fee for $100.00 (10000 cents)
/// let amount = 10_000i128;
/// let fee = fee_rate.calculate_fee_ceil(amount);
/// assert_eq!(fee, Some(250)); // $2.50 fee
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[contracttype]
pub struct Bps(pub u32);

impl Bps {
    /// Constructs a new `Bps` instance.
    ///
    /// # Examples
    ///
    /// ```
    /// use bettapay_common::types::Bps;
    ///
    /// let rate = Bps::new(100); // 1% (100 basis points)
    /// assert_eq!(rate.value(), 100);
    /// ```
    #[must_use]
    pub const fn new(value: u32) -> Self {
        Self(value)
    }

    /// Returns the underlying `u32` basis point value.
    #[must_use]
    pub const fn value(self) -> u32 {
        self.0
    }

    /// Converts basis points to `i128` for safe fee arithmetic.
    #[must_use]
    pub const fn as_i128(self) -> i128 {
        self.0 as i128
    }

    /// Calculates ceil-rounded fee amount for a given gross amount:
    /// `ceil(amount * bps / BPS_DENOMINATOR) = (amount * bps + BPS_DENOMINATOR - 1) / BPS_DENOMINATOR`.
    ///
    /// # Examples
    ///
    /// ```
    /// use bettapay_common::types::Bps;
    ///
    /// let rate = Bps::new(250); // 2.5%
    /// assert_eq!(rate.calculate_fee_ceil(10_000), Some(250));
    /// assert_eq!(rate.calculate_fee_ceil(0), Some(0));
    ///
    /// // Zero rate always returns zero fee
    /// let zero_rate = Bps::new(0);
    /// assert_eq!(zero_rate.calculate_fee_ceil(10_000), Some(0));
    /// ```
    ///
    /// # Checked-math policy (issue #989)
    ///
    /// Every basis-point fee computation is checked: the multiply, the
    /// ceil-rounding add and the division all use `checked_*`, so extreme
    /// inputs return `None` rather than trapping or wrapping. Callers map
    /// `None` to `SettlementError::AmountOverflow`; rule-side bps sums map
    /// overflow to `InvalidFeeBps`.
    ///
    /// Uses checked arithmetic throughout: returns `None` when the intermediate
    /// `amount * bps + (BPS_DENOMINATOR - 1)` would overflow `i128`, so callers
    /// can map the condition to a typed `AmountOverflow` error instead of
    /// trapping with a host arithmetic-overflow panic.
    ///
    /// A zero basis-point rate returns `Some(0)` for any amount.
    #[must_use]
    pub fn calculate_fee_ceil(self, amount: i128) -> Option<i128> {
        let denom = BPS_DENOMINATOR as i128;
        amount
            .checked_mul(self.as_i128())?
            .checked_add(denom - 1)?
            .checked_div(denom)
    }
}

impl From<u32> for Bps {
    fn from(value: u32) -> Self {
        Self(value)
    }
}

impl From<Bps> for u32 {
    fn from(bps: Bps) -> Self {
        bps.0
    }
}

/// Governance fee limits encoded for the cross-contract interface.
#[derive(Clone, Debug, PartialEq, Eq)]
#[contracttype]
pub struct FeeConfig {
    pub platform_fee_bps: u32,
    pub network_fee_bps: u32,
}

/// Configuration governing how merchant payments are settled.
///
/// This struct defines the fee allocation and settlement timing for a merchant,
/// including the platform and network fee shares as well as whether
/// settlement is processed automatically after a delay.
#[derive(Clone, Debug, PartialEq, Eq)]
#[contracttype]
pub struct SettlementRule {
    /// Platform fee charged on each payment, expressed in basis points.
    ///
    /// One basis point is 0.01%, and 100 basis points equals 1%.
    /// This value is used when calculating the platform's share of a payment.
    pub platform_fee_bps: u32,
    /// Network fee charged on each payment, expressed in basis points.
    ///
    /// This represents the portion reserved for network or protocol-related
    /// costs and is combined with other fees as validated elsewhere in the contract.
    pub network_fee_bps: u32,
    /// Number of ledger closes to wait before settlement becomes eligible.
    ///
    /// A value of `0` enables immediate settlement, while larger values delay
    /// settlement until the specified number of ledgers has elapsed.
    pub settlement_delay_ledger: u32,
    /// Indicates whether settlement should occur automatically.
    ///
    /// When set to `true`, settlements may be processed automatically after
    /// the configured settlement delay has elapsed; when `false`, settlement
    /// requires manual or external triggering.
    pub auto_settle: bool,
}

impl SettlementRule {
    /// Returns the platform fee as a typed `Bps` wrapper.
    #[must_use]
    pub fn platform_bps(&self) -> Bps {
        Bps::new(self.platform_fee_bps)
    }

    /// Returns the network fee as a typed `Bps` wrapper.
    #[must_use]
    pub fn network_bps(&self) -> Bps {
        Bps::new(self.network_fee_bps)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use soroban_sdk::xdr::{FromXdr, ToXdr};
    use soroban_sdk::{contracttype, Env, IntoVal, Map, Symbol, TryFromVal, TryIntoVal, Val};

    #[derive(Clone)]
    #[contracttype]
    struct LegacySettlementRule {
        pub platform_fee_bps: u32,
        pub network_fee_bps: u32,
        pub settlement_delay_ledger: u32,
        pub auto_settle: bool,
    }

    #[derive(Clone)]
    #[contracttype]
    struct LegacyFeeConfig {
        pub platform_fee_bps: u32,
        pub network_fee_bps: u32,
    }

    #[test]
    fn settlement_rule_xdr_and_val_layout_match_legacy_fields() {
        let env = Env::default();
        let rule = SettlementRule {
            platform_fee_bps: 100,
            network_fee_bps: 50,
            settlement_delay_ledger: 10,
            auto_settle: true,
        };
        let legacy = LegacySettlementRule {
            platform_fee_bps: 100,
            network_fee_bps: 50,
            settlement_delay_ledger: 10,
            auto_settle: true,
        };

        let xdr = rule.to_xdr(&env);
        assert_eq!(xdr, legacy.to_xdr(&env));
        let decoded = SettlementRule::from_xdr(&env, &xdr)
            .expect("SettlementRule XDR must round-trip");
        assert_eq!(decoded.to_xdr(&env), xdr);

        let val: Val = rule.clone().try_into_val(&env).unwrap();
        let decoded = SettlementRule::try_from_val(&env, &val)
            .expect("SettlementRule Val must round-trip");
        assert_eq!(decoded.to_xdr(&env), xdr);

        let fields: Map<Symbol, Val> = Map::try_from_val(&env, &val).unwrap();
        assert_eq!(fields.len(), 4);
        for field in [
            "platform_fee_bps",
            "network_fee_bps",
            "settlement_delay_ledger",
            "auto_settle",
        ] {
            assert!(fields.contains_key(Symbol::new(&env, field)));
        }
        assert_eq!(
            fields.get(Symbol::new(&env, "platform_fee_bps")),
            Some(rule.platform_fee_bps.into_val(&env))
        );
        assert_eq!(
            fields.get(Symbol::new(&env, "network_fee_bps")),
            Some(rule.network_fee_bps.into_val(&env))
        );
        assert_eq!(
            fields.get(Symbol::new(&env, "settlement_delay_ledger")),
            Some(rule.settlement_delay_ledger.into_val(&env))
        );
        assert_eq!(
            fields.get(Symbol::new(&env, "auto_settle")),
            Some(rule.auto_settle.into_val(&env))
        );

        let zero_rule = SettlementRule {
            platform_fee_bps: 0,
            network_fee_bps: 0,
            settlement_delay_ledger: 0,
            auto_settle: false,
        };
        let zero_xdr = zero_rule.to_xdr(&env);
        let zero_decoded = SettlementRule::from_xdr(&env, &zero_xdr)
            .expect("zero-valued SettlementRule XDR must round-trip");
        assert_eq!(zero_decoded.to_xdr(&env), zero_xdr);
    }

    #[test]
    fn fee_config_xdr_and_val_layout_match_legacy_fields() {
        let env = Env::default();
        let config = FeeConfig {
            platform_fee_bps: 0,
            network_fee_bps: 0,
        };
        let legacy = LegacyFeeConfig {
            platform_fee_bps: 0,
            network_fee_bps: 0,
        };

        let xdr = config.to_xdr(&env);
        assert_eq!(xdr, legacy.to_xdr(&env));
        let decoded =
            FeeConfig::from_xdr(&env, &xdr).expect("FeeConfig XDR must round-trip");
        assert_eq!(decoded.to_xdr(&env), xdr);

        let val: Val = config.clone().try_into_val(&env).unwrap();
        let decoded =
            FeeConfig::try_from_val(&env, &val).expect("FeeConfig Val must round-trip");
        assert_eq!(decoded.to_xdr(&env), xdr);

        let fields: Map<Symbol, Val> = Map::try_from_val(&env, &val).unwrap();
        assert_eq!(fields.len(), 2);
        assert_eq!(
            fields.get(Symbol::new(&env, "platform_fee_bps")),
            Some(config.platform_fee_bps.into_val(&env))
        );
        assert_eq!(
            fields.get(Symbol::new(&env, "network_fee_bps")),
            Some(config.network_fee_bps.into_val(&env))
        );
    }

    #[test]
    fn bps_new_value_and_conversions_cover_zero_and_u32_max() {
        for value in [0u32, crate::constants::MAX_FEE_BPS, u32::MAX] {
            let bps = Bps::new(value);

            assert_eq!(bps.value(), value);
            assert_eq!(bps.as_i128(), i128::from(value));
            assert_eq!(u32::from(bps), value);
            assert_eq!(Bps::from(value), bps);
        }
    }

    #[test]
    fn bps_calculate_fee_ceil_covers_zero_and_max_fee_rates() {
        assert_eq!(Bps::new(0).calculate_fee_ceil(i128::MAX), Some(0));
        assert_eq!(
            Bps::new(crate::constants::MAX_FEE_BPS).calculate_fee_ceil(1),
            Some(1)
        );
        assert_eq!(
            Bps::new(crate::constants::MAX_FEE_BPS).calculate_fee_ceil(10_000),
            Some(5_000)
        );
    }

    #[test]
    fn bps_calculate_fee_ceil_returns_none_on_multiplication_or_rounding_overflow() {
        assert_eq!(Bps::new(u32::MAX).calculate_fee_ceil(i128::MAX), None);
        assert_eq!(Bps::new(1).calculate_fee_ceil(i128::MAX - 5_000), None);
    }

    #[test]
    fn settlement_rule_bps_helpers_match_fields() {
        let rule = SettlementRule {
            platform_fee_bps: 125,
            network_fee_bps: 250,
            settlement_delay_ledger: 10,
            auto_settle: true,
        };

        assert_eq!(rule.platform_bps(), Bps::new(rule.platform_fee_bps));
        assert_eq!(rule.network_bps(), Bps::new(rule.network_fee_bps));
    }

    #[test]
    fn settlement_rule_partial_eq_and_debug() {
        let rule1 = SettlementRule {
            platform_fee_bps: 100,
            network_fee_bps: 50,
            settlement_delay_ledger: 10,
            auto_settle: true,
        };
        let rule2 = SettlementRule {
            platform_fee_bps: 100,
            network_fee_bps: 50,
            settlement_delay_ledger: 10,
            auto_settle: true,
        };
        let rule3 = SettlementRule {
            platform_fee_bps: 101,
            network_fee_bps: 50,
            settlement_delay_ledger: 10,
            auto_settle: true,
        };

        assert_eq!(rule1, rule2);
        assert_ne!(rule1, rule3);

        extern crate std;
        use std::format;
        let formatted = format!("{:?}", rule1);
        assert!(formatted.contains("SettlementRule"));
        assert!(formatted.contains("platform_fee_bps: 100"));
    }

    #[test]
    fn bps_partial_eq_and_debug() {
        let bps1 = Bps::new(100);
        let bps2 = Bps::new(100);
        let bps3 = Bps::new(200);

        assert_eq!(bps1, bps2);
        assert_ne!(bps1, bps3);

        extern crate std;
        use std::format;
        let formatted = format!("{:?}", bps1);
        assert!(formatted.contains("Bps(100)"));
    }
}
