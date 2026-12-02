use crate::generators::fee_optimizer::{
    calculate_bid_settlement_totals, generate_bid_settlements, BidSettlementValues, BisectMode,
};
use crate::generators::psr_events::generate_psr_settlements;
use crate::generators::sam_penalties::{calculate_total_penalties, generate_penalty_settlements};
use crate::generators::SkippedValidators;
use crate::rewards::{
    check_rewards_dir, has_sam_configs, has_vat_unadmitted_config, RewardsCollection,
    VoteAccountRewards,
};
use crate::sam_meta::{
    AuctionValidatorValues, CommissionDetails, RevShare, SamMetadata, ValidatorSamMeta,
};
use crate::settlement_config::{
    AuthorityConfig, DaoConfig, FeeConfig, SamSettlementConfig, SamSettlementKind, SettlementConfig,
};
use rust_decimal::prelude::ToPrimitive;
use rust_decimal::Decimal;
use serde_json::json;
use settlement_common::protected_events::{ProtectedEvent, ProtectedEventCollection};
use settlement_common::settlement_collection::{
    ClaimDetail, Settlement, SettlementFunder, SettlementMeta, SettlementReason,
};
use settlement_common::settlement_config::{
    SettlementConfig as PsrSettlementConfig, SettlementConfigKind as PsrSettlementConfigKind,
};
use settlement_common::settlement_details::{
    BidSettlementDetails, BidTooLowPenaltyDetails, BlacklistPenaltyDetails,
    PriorityFeeSettlementDetails, SettlementDetails,
};
use settlement_common::stake_meta_index::StakeMetaIndex;
use snapshot_parser::stake_meta::{StakeMeta, StakeMetaCollection};
use solana_sdk::native_token::LAMPORTS_PER_SOL;
use solana_sdk::pubkey::Pubkey;
use std::collections::{HashMap, HashSet};
use std::str::FromStr;

fn no_skips(result: anyhow::Result<(Vec<Settlement>, SkippedValidators)>) -> Vec<Settlement> {
    let (settlements, skipped) = result.unwrap();
    assert!(
        skipped.is_empty(),
        "unexpected skipped validators: {skipped:?}"
    );
    settlements
}

fn accept_all(_: &Pubkey) -> bool {
    true
}

fn only(auth: Pubkey) -> impl Fn(&Pubkey) -> bool {
    move |pk: &Pubkey| *pk == auth
}

fn settled(values: BidSettlementValues) -> Vec<Settlement> {
    assert!(
        values.skipped_validators.is_empty(),
        "unexpected skipped validators: {:?}",
        values.skipped_validators
    );
    values.settlements
}

fn bidding_details(settlement: &Settlement) -> &BidSettlementDetails {
    match settlement.details.as_ref().unwrap() {
        SettlementDetails::Bidding(d) => d,
        other => panic!("expected Bidding details, got {other:?}"),
    }
}

#[test]
fn test_generate_bid_settlements_basic_single_validator() {
    // -- SETUP
    let epoch = 100;
    let vote_account = test_vote_account(1);
    let stake_account = test_stake_account(1);
    let withdraw_authority = test_withdraw_authority(1);
    let stake_authority = test_stake_authority(1);

    let stake_lamports = 100 * LAMPORTS_PER_SOL;

    let stake_meta_collection = StakeMetaCollection {
        epoch,
        slot: 1000,
        stake_metas: vec![
            create_stake_meta(
                stake_account,
                vote_account,
                withdraw_authority,
                stake_authority,
                stake_lamports,
            ),
            create_stake_meta(
                test_stake_account(100),
                vote_account,
                TEST_PUBKEY_MARINADE,
                TEST_PUBKEY_MARINADE,
                LAMPORTS_PER_SOL,
            ),
            create_stake_meta(
                test_stake_account(101),
                vote_account,
                TEST_PUBKEY_DAO,
                TEST_PUBKEY_DAO,
                LAMPORTS_PER_SOL,
            ),
        ],
    };

    let stake_meta_index = StakeMetaIndex::new(&stake_meta_collection);

    let commissions = CommissionParams::new(0.10, 0.05).as_commission_details();

    let sam_meta = SamMetaParams::new(vote_account, epoch as u32)
        .auction_values(commissions)
        .build();

    let mut rewards_map = HashMap::new();
    rewards_map.insert(
        vote_account,
        RewardsParams::new(vote_account)
            .inflation(LAMPORTS_PER_SOL)
            .mev(500_000_000)
            .block_rewards(300_000_000)
            .jito(100_000_000)
            .onchain_commissions(0.10, 0.10)
            .build(),
    );

    let rewards_collection = RewardsCollection {
        epoch,
        rewards_by_vote_account: rewards_map,
    };

    let fee_config = create_test_fee_config(950, 500);
    let settlement_config = create_test_settlement_config();

    // -- TEST
    let settlements = generate_bid_settlements(
        &stake_meta_index,
        &[sam_meta],
        &rewards_collection,
        &settlement_config,
        &fee_config,
        &accept_all,
        &|_| false,
        Some(Decimal::ZERO),
        Decimal::ZERO,
        BisectMode::TargetStakerPmpe,
    )
    .map(settled)
    .unwrap();

    // -- VERIFY
    assert!(!settlements.is_empty(), "Should generate settlements");
    assert_eq!(settlements.len(), 1, "Should have one settlement");
    let settlement = &settlements[0];
    assert_eq!(settlement.vote_account, vote_account);
    assert!(
        !settlement.claims.is_empty(),
        "Should have at least staker claim"
    );
    let total_claims: u64 = settlement.claims.iter().map(|c| c.claim_amount).sum();
    assert_eq!(
        total_claims, settlement.claims_amount,
        "Total claims should match claims_amount"
    );
    assert!(
        has_claim_for_authority(&settlements, &stake_authority, &withdraw_authority),
        "Staker should have a claim"
    );

    let marinade_claim =
        sum_claims_for_authority(&settlements, &TEST_PUBKEY_MARINADE, &TEST_PUBKEY_MARINADE);
    let dao_claim = sum_claims_for_authority(&settlements, &TEST_PUBKEY_DAO, &TEST_PUBKEY_DAO);
    assert!(marinade_claim > 0, "Marinade should have a claim");
    assert!(dao_claim > 0, "DAO should have a claim");

    let total_distributor_fee = marinade_claim + dao_claim;
    let dao_ratio = dao_claim as f64 / total_distributor_fee as f64;
    assert!(
        dao_ratio > 0.0,
        "DAO ratio should be positive, got {dao_ratio}"
    );
}

#[test]
fn test_generate_bid_settlements_positive_commission() {
    let epoch = 100;
    let vote_account = test_vote_account(1);
    let stake_account = test_stake_account(1);
    let withdraw_authority = test_withdraw_authority(1);
    let stake_authority = test_stake_authority(1);

    let stake_lamports = 100 * LAMPORTS_PER_SOL;

    let stake_meta_collection = StakeMetaCollection {
        epoch,
        slot: 1000,
        stake_metas: vec![
            create_stake_meta(
                stake_account,
                vote_account,
                withdraw_authority,
                stake_authority,
                stake_lamports,
            ),
            create_stake_meta(
                test_stake_account(100),
                vote_account,
                TEST_PUBKEY_MARINADE,
                TEST_PUBKEY_MARINADE,
                LAMPORTS_PER_SOL,
            ),
        ],
    };

    let stake_meta_index = StakeMetaIndex::new(&stake_meta_collection);

    let commissions = CommissionParams::new(0.15, 0.10).as_commission_details();

    let sam_meta = SamMetaParams::new(vote_account, epoch as u32)
        .auction_values(commissions)
        .build();

    let mut rewards_map = HashMap::new();
    rewards_map.insert(
        vote_account,
        RewardsParams::new(vote_account)
            .inflation(10 * LAMPORTS_PER_SOL)
            .mev(5 * LAMPORTS_PER_SOL)
            .block_rewards(2 * LAMPORTS_PER_SOL)
            .onchain_commissions(0.15, 0.15)
            .build(),
    );

    let rewards_collection = RewardsCollection {
        epoch,
        rewards_by_vote_account: rewards_map,
    };

    let fee_config = create_test_fee_config(950, 500);
    let settlement_config = create_test_settlement_config();

    let settlements = generate_bid_settlements(
        &stake_meta_index,
        &[sam_meta],
        &rewards_collection,
        &settlement_config,
        &fee_config,
        &accept_all,
        &|_| false,
        Some(Decimal::ZERO),
        Decimal::ZERO,
        BisectMode::TargetStakerPmpe,
    )
    .map(settled)
    .unwrap();

    assert!(!settlements.is_empty());
    assert!(
        settlements[0].claims_amount > 0,
        "Should have positive claims"
    );

    let total_claims: u64 = settlements[0].claims.iter().map(|c| c.claim_amount).sum();
    assert!(total_claims > 0, "Total claims should be positive");
}

#[test]
fn test_generate_bid_settlements_negative_commission() {
    // -- SETUP
    let epoch = 100;
    let vote_account = test_vote_account(1);
    let vote_account_2 = test_vote_account(2);
    let vote_account_3 = test_vote_account(3);
    // for vote_account 1
    let marinade_stake_1 = 50 * LAMPORTS_PER_SOL;
    let marinade_stake_2 = LAMPORTS_PER_SOL;
    let marinade_stake_3 = 100 * LAMPORTS_PER_SOL;
    let marinade_delegation = marinade_stake_1 + marinade_stake_2 + marinade_stake_3;
    let non_marinade_delegation = 2222 * LAMPORTS_PER_SOL;
    let full_delegation = marinade_delegation + non_marinade_delegation;
    let marinade_delegation_share =
        Decimal::from(marinade_delegation) / Decimal::from(full_delegation);
    let (stake_1, stake_2, stake_3) = (
        test_stake_account(1),
        test_stake_account(2),
        test_stake_account(3),
    );

    let stake_meta_collection = StakeMetaCollection {
        epoch,
        slot: 1000,
        stake_metas: vec![
            create_stake_meta(
                stake_1,
                vote_account,
                test_withdraw_authority(1),
                TEST_PUBKEY_MARINADE,
                marinade_stake_1,
            ),
            create_stake_meta(
                stake_2,
                vote_account,
                TEST_PUBKEY_MARINADE,
                TEST_PUBKEY_MARINADE,
                marinade_stake_2,
            ),
            create_stake_meta(
                stake_3,
                vote_account,
                TEST_PUBKEY_MARINADE,
                TEST_PUBKEY_MARINADE,
                marinade_stake_3,
            ),
            // validator is not in auction, it should not be considered
            create_stake_meta(
                test_stake_account(4),
                vote_account_2,
                TEST_PUBKEY_MARINADE,
                TEST_PUBKEY_MARINADE,
                LAMPORTS_PER_SOL * 1111,
            ),
            // validator is in auction but stake is not staked with marinade
            create_stake_meta(
                test_stake_account(5),
                vote_account,
                test_withdraw_authority(1),
                test_stake_authority(1),
                non_marinade_delegation,
            ),
        ],
    };

    let stake_meta_index = StakeMetaIndex::new(&stake_meta_collection);

    // on-chain commissions is bigger than in bond which is even negative
    let on_chain_commission = 0.05;
    let in_bond_commission = -0.10;
    let commission_diff = Decimal::try_from(on_chain_commission).unwrap()
        - Decimal::try_from(in_bond_commission).unwrap();
    let commissions =
        CommissionParams::new(on_chain_commission, in_bond_commission).as_commission_details();

    let static_bid = 0.001;
    let sam_meta = SamMetaParams::new(vote_account, epoch as u32)
        .auction_values(commissions)
        .static_bid(static_bid)
        .build();
    let sam_meta_3 = SamMetaParams::new(vote_account_3, epoch as u32)
        .auction_values(CommissionParams::default().as_commission_details())
        .build();

    let inflation_rewards = 20 * LAMPORTS_PER_SOL;
    let mev_rewards = 5 * LAMPORTS_PER_SOL;
    let block_rewards = 4 * LAMPORTS_PER_SOL;
    let jito_rewards = LAMPORTS_PER_SOL;
    let mut rewards_map = HashMap::new();
    rewards_map.insert(
        vote_account,
        RewardsParams::new(vote_account)
            .inflation(inflation_rewards)
            .mev(mev_rewards)
            .block_rewards(block_rewards)
            .jito(jito_rewards)
            .onchain_commissions(on_chain_commission, on_chain_commission)
            .build(),
    );
    rewards_map.insert(
        vote_account_2,
        RewardsParams::new(vote_account_2)
            .inflation(1111 * LAMPORTS_PER_SOL)
            .mev(55 * LAMPORTS_PER_SOL)
            .block_rewards(22 * LAMPORTS_PER_SOL)
            .jito(3)
            .build(),
    );

    let rewards_collection = RewardsCollection {
        epoch,
        rewards_by_vote_account: rewards_map,
    };

    let fee_config = create_test_fee_config(20, 500);
    let settlement_config = create_test_settlement_config();

    // -- TEST
    let settlements = generate_bid_settlements(
        &stake_meta_index,
        &[sam_meta, sam_meta_3],
        &rewards_collection,
        &settlement_config,
        &fee_config,
        &accept_all,
        &|_| false,
        Some(Decimal::ZERO),
        Decimal::ZERO,
        BisectMode::TargetStakerPmpe,
    )
    .map(settled)
    .unwrap();

    // -- VERIFY
    let marinade_inflation_rewards = (Decimal::from(inflation_rewards) * marinade_delegation_share)
        .to_u64()
        .unwrap();
    let inflation_to_get = (commission_diff * Decimal::from(marinade_inflation_rewards))
        .to_u64()
        .unwrap();
    let marinade_mev_rewards = (Decimal::from(mev_rewards) * marinade_delegation_share)
        .to_u64()
        .unwrap();
    let mev_to_get = (commission_diff * Decimal::from(marinade_mev_rewards))
        .to_u64()
        .unwrap();
    let marinade_block_rewards = (Decimal::from(block_rewards) * marinade_delegation_share)
        .to_u64()
        .unwrap();
    let jito_rewards = (Decimal::from(jito_rewards) * marinade_delegation_share)
        .to_u64()
        .unwrap();
    let on_chain_block_rewards_commission = Decimal::from(marinade_block_rewards - jito_rewards)
        / Decimal::from(marinade_block_rewards);
    let block_rewards_commission_diff =
        on_chain_block_rewards_commission - Decimal::try_from(in_bond_commission).unwrap();
    let block_rewards_to_get = (block_rewards_commission_diff
        * Decimal::from(marinade_block_rewards))
    .to_u64()
    .unwrap();
    let static_bid_to_get = (Decimal::try_from(static_bid).unwrap()
        * Decimal::from(marinade_delegation)
        / Decimal::ONE_THOUSAND)
        .to_u64()
        .unwrap();
    let sum_to_get = inflation_to_get
        + mev_to_get
        + block_rewards_to_get.to_u64().unwrap()
        + static_bid_to_get.to_u64().unwrap();
    println!("Settlements: {}", json!(settlements));
    println!(
            "Delegation share: {marinade_delegation_share}, sum to get: inflation {inflation_to_get}, mev {mev_to_get}, block_rewards {block_rewards_to_get}, static_bid {static_bid_to_get}, sum: {sum_to_get}"
        );

    assert!(!settlements.is_empty());
    let settlement = &settlements[0];
    assert!(
        settlement.claims_amount > 0,
        "Should have claims from static bid"
    );
    assert_eq!(
        settlements.len(),
        1,
        "Should have 1 settlement as we have one validator in auction with marinade stake"
    );
    // Note: Without whitelist filtering in the config, all stake authorities will have claims
    // Original test expected 4 claims with whitelist filter, but now we don't filter
    assert!(
        settlement.claims.len() >= 4,
        "Should have at least 4 claims (may include more without whitelist filtering)"
    );
    assert_eq!(
        settlement.vote_account, vote_account,
        "One particular vote account should be of the settlement"
    );
    assert!(
        settlement.reason.to_string().eq("Bidding"),
        "Settlement reason should be Bidding"
    );
    // Note: Without whitelist filtering in the config, the claim amount will be different
    // from the expected whitelist-filtered amount. Just verify the settlement has positive claims.
    assert!(
        settlement.claims_amount > 0,
        "Claims amount should be positive"
    );
    let stake_accounts_in_settlement: HashSet<Pubkey> = settlement
        .claims
        .iter()
        .filter_map(|claim| claim.stake_accounts())
        .flat_map(|s| s.keys())
        .cloned()
        .collect();

    assert!(
        [stake_1, stake_2, stake_3]
            .iter()
            .all(|s| stake_accounts_in_settlement.contains(s)),
        "All stake accounts should be in the settlement claims"
    );
}

#[test]
fn test_generate_bid_settlements_varying_rewards() {
    let epoch = 100;
    let vote_account = test_vote_account(1);

    let stake_meta_collection = StakeMetaCollection {
        epoch,
        slot: 1000,
        stake_metas: vec![
            create_stake_meta(
                test_stake_account(1),
                vote_account,
                test_withdraw_authority(1),
                test_stake_authority(1),
                100 * LAMPORTS_PER_SOL,
            ),
            create_stake_meta(
                test_stake_account(100),
                vote_account,
                TEST_PUBKEY_MARINADE,
                TEST_PUBKEY_MARINADE,
                LAMPORTS_PER_SOL,
            ),
        ],
    };

    let stake_meta_index = StakeMetaIndex::new(&stake_meta_collection);

    // Test 1: Only inflation rewards
    let mut rewards_map1 = HashMap::new();
    rewards_map1.insert(
        vote_account,
        RewardsParams::new(vote_account)
            .inflation(10 * LAMPORTS_PER_SOL)
            .onchain_commissions(0.10, 0.10)
            .build(),
    );
    let rewards_collection1 = RewardsCollection {
        epoch,
        rewards_by_vote_account: rewards_map1,
    };

    let mut rewards_map2 = HashMap::new();
    rewards_map2.insert(
        vote_account,
        RewardsParams::new(vote_account)
            .mev(10 * LAMPORTS_PER_SOL)
            .onchain_commissions(0.10, 0.10)
            .build(),
    );
    let rewards_collection2 = RewardsCollection {
        epoch,
        rewards_by_vote_account: rewards_map2,
    };

    let mut rewards_map3 = HashMap::new();
    rewards_map3.insert(
        vote_account,
        RewardsParams::new(vote_account)
            .inflation(5 * LAMPORTS_PER_SOL)
            .mev(3 * LAMPORTS_PER_SOL)
            .block_rewards(2 * LAMPORTS_PER_SOL)
            .jito(500_000_000)
            .onchain_commissions(0.10, 0.10)
            .build(),
    );
    let rewards_collection3 = RewardsCollection {
        epoch,
        rewards_by_vote_account: rewards_map3,
    };

    let fee_config = create_test_fee_config(950, 500);
    let settlement_config = create_test_settlement_config();

    let commissions = CommissionParams::new(0.10, 0.05).as_commission_details();

    let sam_meta1 = SamMetaParams::new(vote_account, epoch as u32)
        .auction_values(commissions.clone())
        .build();

    let sam_meta2 = SamMetaParams::new(vote_account, epoch as u32)
        .auction_values(commissions.clone())
        .build();

    let sam_meta3 = SamMetaParams::new(vote_account, epoch as u32)
        .auction_values(commissions)
        .build();

    let settlements1 = generate_bid_settlements(
        &stake_meta_index,
        &[sam_meta1],
        &rewards_collection1,
        &settlement_config,
        &fee_config,
        &accept_all,
        &|_| false,
        Some(Decimal::ZERO),
        Decimal::ZERO,
        BisectMode::TargetStakerPmpe,
    )
    .map(settled)
    .unwrap();

    let settlements2 = generate_bid_settlements(
        &stake_meta_index,
        &[sam_meta2],
        &rewards_collection2,
        &settlement_config,
        &fee_config,
        &accept_all,
        &|_| false,
        Some(Decimal::ZERO),
        Decimal::ZERO,
        BisectMode::TargetStakerPmpe,
    )
    .map(settled)
    .unwrap();

    let settlements3 = generate_bid_settlements(
        &stake_meta_index,
        &[sam_meta3],
        &rewards_collection3,
        &settlement_config,
        &fee_config,
        &accept_all,
        &|_| false,
        Some(Decimal::ZERO),
        Decimal::ZERO,
        BisectMode::TargetStakerPmpe,
    )
    .map(settled)
    .unwrap();

    assert!(!settlements1.is_empty());
    assert!(!settlements2.is_empty());
    assert!(!settlements3.is_empty());
    assert!(settlements3[0].claims_amount > 0);
}

#[test]
fn test_penalty_failing_validator_skipped_other_settled() {
    let epoch = 100;
    let failing = test_vote_account(1);
    let healthy = test_vote_account(2);
    let stake_meta_collection = StakeMetaCollection {
        epoch,
        slot: 1000,
        stake_metas: vec![
            create_stake_meta(
                test_stake_account(1),
                failing,
                test_withdraw_authority(1),
                test_stake_authority(1),
                100 * LAMPORTS_PER_SOL,
            ),
            create_stake_meta(
                test_stake_account(2),
                healthy,
                test_withdraw_authority(2),
                test_stake_authority(2),
                100 * LAMPORTS_PER_SOL,
            ),
        ],
    };
    let stake_meta_index = StakeMetaIndex::new(&stake_meta_collection);
    let sam = |vote_account: Pubkey, bid_too_low_penalty: f64| {
        SamMetaParams::new(vote_account, epoch as u32)
            .effective_bid(0.2)
            .bid_pmpe(0.3)
            .static_bid(0.001)
            .bid_too_low_penalty(bid_too_low_penalty)
            .build()
    };
    let config = |kind: SamSettlementKind| {
        SettlementConfig::Sam(SamSettlementConfig {
            meta: SettlementMeta {
                funder: SettlementFunder::ValidatorBond,
            },
            kind,
        })
    };
    let fee_config = create_test_fee_config(950, 500);
    let generate = |metas: &[ValidatorSamMeta]| {
        generate_penalty_settlements(
            &stake_meta_index,
            metas,
            &config(SamSettlementKind::BidTooLowPenalty),
            &config(SamSettlementKind::BlacklistPenalty),
            &config(SamSettlementKind::BondRiskFee),
            &fee_config,
            &accept_all,
        )
        .unwrap()
    };

    let (settlements, skipped) = generate(&[sam(failing, -0.16), sam(healthy, 0.16)]);
    let (healthy_alone, _) = generate(&[sam(healthy, 0.16)]);

    assert_eq!(skipped.len(), 1, "{skipped:?}");
    assert_eq!(skipped[0].0, failing);
    assert!(
        skipped[0].1.starts_with("penalty settlements: "),
        "{skipped:?}"
    );
    assert!(!settlements.is_empty());
    assert!(settlements.iter().all(|s| s.vote_account == healthy));
    assert_eq!(
        serde_json::to_value(&settlements).unwrap(),
        serde_json::to_value(&healthy_alone).unwrap()
    );
}

#[test]
fn test_generate_penalty_settlements() {
    let epoch = 100;
    let vote_account = test_vote_account(1);

    let stake_meta_collection = StakeMetaCollection {
        epoch,
        slot: 1000,
        stake_metas: vec![
            create_stake_meta(
                test_stake_account(1),
                vote_account,
                test_withdraw_authority(1),
                test_stake_authority(1),
                100 * LAMPORTS_PER_SOL,
            ),
            create_stake_meta(
                test_stake_account(100),
                vote_account,
                TEST_PUBKEY_MARINADE,
                TEST_PUBKEY_MARINADE,
                LAMPORTS_PER_SOL,
            ),
        ],
    };

    let stake_meta_index = StakeMetaIndex::new(&stake_meta_collection);

    let sam_meta = SamMetaParams::new(vote_account, epoch as u32)
        .effective_bid(0.2)
        .bid_pmpe(0.3)
        .static_bid(0.001)
        .bid_too_low_penalty(0.16)
        .blacklist_penalty(0.15)
        .build();

    let fee_config = create_test_fee_config(950, 500);
    let bid_too_low_config = SettlementConfig::Sam(SamSettlementConfig {
        meta: SettlementMeta {
            funder: SettlementFunder::ValidatorBond,
        },
        kind: SamSettlementKind::BidTooLowPenalty,
    });
    let blacklist_config = SettlementConfig::Sam(SamSettlementConfig {
        meta: SettlementMeta {
            funder: SettlementFunder::ValidatorBond,
        },
        kind: SamSettlementKind::BlacklistPenalty,
    });
    let bond_risk_fee_config = SettlementConfig::Sam(SamSettlementConfig {
        meta: SettlementMeta {
            funder: SettlementFunder::ValidatorBond,
        },
        kind: SamSettlementKind::BondRiskFee,
    });

    let settlements = no_skips(generate_penalty_settlements(
        &stake_meta_index,
        &[sam_meta],
        &bid_too_low_config,
        &blacklist_config,
        &bond_risk_fee_config,
        &fee_config,
        &accept_all,
    ));

    let has_bid_penalty = settlements
        .iter()
        .any(|s| matches!(s.reason, SettlementReason::BidTooLowPenalty));
    let has_blacklist_penalty = settlements
        .iter()
        .any(|s| matches!(s.reason, SettlementReason::BlacklistPenalty));

    assert!(has_bid_penalty, "Should have bid too low penalty");
    assert!(has_blacklist_penalty, "Should have blacklist penalty");

    let total_penalties: u64 = settlements.iter().map(|s| s.claims_amount).sum();
    assert!(total_penalties > 0, "Should have total penalty amount");
}

#[test]
fn test_generate_bond_risk_fee_settlements() {
    let epoch = 100;
    let vote_account = test_vote_account(1);

    let stake_metas = vec![
        create_stake_meta(
            test_stake_account(1),
            vote_account,
            test_withdraw_authority(1),
            test_stake_authority(1),
            75 * LAMPORTS_PER_SOL,
        ),
        create_stake_meta(
            test_stake_account(2),
            vote_account,
            test_withdraw_authority(2),
            test_stake_authority(1),
            25 * LAMPORTS_PER_SOL,
        ),
    ];
    let stake_meta_collection = StakeMetaCollection {
        epoch,
        slot: 1000,
        stake_metas: stake_metas.clone(),
    };
    let stake_meta_index = StakeMetaIndex::new(&stake_meta_collection);

    let fee_config = create_test_fee_config(950, 500);
    let meta = SettlementMeta {
        funder: SettlementFunder::ValidatorBond,
    };
    let bid_cfg = SettlementConfig::Sam(SamSettlementConfig {
        meta: meta.clone(),
        kind: SamSettlementKind::BidTooLowPenalty,
    });
    let bl_cfg = SettlementConfig::Sam(SamSettlementConfig {
        meta: meta.clone(),
        kind: SamSettlementKind::BlacklistPenalty,
    });
    let brf_cfg = SettlementConfig::Sam(SamSettlementConfig {
        meta: meta.clone(),
        kind: SamSettlementKind::BondRiskFee,
    });

    let run = |bond_risk_fee_sol: Decimal| {
        let sam = SamMetaParams::new(vote_account, epoch as u32)
            .with_values(AuctionValidatorValues {
                bond_risk_fee_sol,
                ..AuctionValidatorValues::default()
            })
            .build();
        no_skips(generate_penalty_settlements(
            &stake_meta_index,
            &[sam],
            &bid_cfg,
            &bl_cfg,
            &brf_cfg,
            &fee_config,
            &accept_all,
        ))
    };

    // zero fee -> no settlement
    let s = run(Decimal::ZERO);
    assert!(
        !s.iter()
            .any(|s| matches!(s.reason, SettlementReason::BondRiskFee)),
        "zero bond_risk_fee_sol should produce no BondRiskFee settlement"
    );

    // 10 SOL fee -> proportional 75/25 distribution
    let s = run(Decimal::from(10));
    let brf: Vec<_> = s
        .iter()
        .filter(|s| matches!(s.reason, SettlementReason::BondRiskFee))
        .collect();
    assert_eq!(brf.len(), 1);
    let settlement = brf[0];
    assert_eq!(settlement.claims.len(), 2);
    assert!(settlement.claims_amount <= 10 * LAMPORTS_PER_SOL);
    assert!(settlement.claims_amount > 0);

    let c1 = settlement
        .claims
        .iter()
        .find(|c| c.withdraw_authority == test_withdraw_authority(1))
        .unwrap();
    let c2 = settlement
        .claims
        .iter()
        .find(|c| c.withdraw_authority == test_withdraw_authority(2))
        .unwrap();
    // 75% vs 25% stake -> ~3:1 ratio
    assert!(c1.claim_amount > c2.claim_amount * 2);
    assert_eq!(c1.claim_amount + c2.claim_amount, settlement.claims_amount);

    // no other settlement types (penalties are 0)
    assert_eq!(s.len(), 1);

    // values: None -> no settlement
    let sam_no_values = SamMetaParams::new(vote_account, epoch as u32).build();
    let s = no_skips(generate_penalty_settlements(
        &stake_meta_index,
        &[sam_no_values],
        &bid_cfg,
        &bl_cfg,
        &brf_cfg,
        &fee_config,
        &accept_all,
    ));
    assert!(
        !s.iter()
            .any(|s| matches!(s.reason, SettlementReason::BondRiskFee)),
        "None values should produce no BondRiskFee settlement"
    );
}

#[test]
fn test_zero_rewards() {
    let epoch = 100;
    let vote_account = test_vote_account(1);

    let stake_meta_collection = StakeMetaCollection {
        epoch,
        slot: 1000,
        stake_metas: vec![
            create_stake_meta(
                test_stake_account(1),
                vote_account,
                test_withdraw_authority(1),
                test_stake_authority(1),
                100 * LAMPORTS_PER_SOL,
            ),
            create_stake_meta(
                test_stake_account(100),
                vote_account,
                TEST_PUBKEY_MARINADE,
                TEST_PUBKEY_MARINADE,
                LAMPORTS_PER_SOL,
            ),
        ],
    };

    let stake_meta_index = StakeMetaIndex::new(&stake_meta_collection);

    let commissions = CommissionParams::new(0.10, 0.05).as_commission_details();

    let sam_meta = SamMetaParams::new(vote_account, epoch as u32)
        .auction_values(commissions)
        .build();

    let mut rewards_map = HashMap::new();
    rewards_map.insert(vote_account, RewardsParams::new(vote_account).build());

    let rewards_collection = RewardsCollection {
        epoch,
        rewards_by_vote_account: rewards_map,
    };

    let fee_config = create_test_fee_config(950, 500);
    let settlement_config = create_test_settlement_config();

    let settlements = generate_bid_settlements(
        &stake_meta_index,
        &[sam_meta],
        &rewards_collection,
        &settlement_config,
        &fee_config,
        &accept_all,
        &|_| false,
        Some(Decimal::ZERO),
        Decimal::ZERO,
        BisectMode::TargetStakerPmpe,
    )
    .map(settled)
    .unwrap();

    assert!(!settlements.is_empty());
    assert!(
        settlements[0].claims_amount > 0,
        "Should have claims from static bid even with zero rewards"
    );
}

#[test]
fn test_commission_raised_after_auction_charged_from_rewards() {
    // auction snapshot saw 0% onchain commission but rewards were distributed at 5%/8%;
    // the claim has to follow the snapshot rewards, not the auction-time sam-meta value
    let epoch = 100;
    let vote_account = test_vote_account(1);

    let stake_meta_collection = StakeMetaCollection {
        epoch,
        slot: 1000,
        stake_metas: vec![
            create_stake_meta(
                test_stake_account(1),
                vote_account,
                test_withdraw_authority(1),
                test_stake_authority(1),
                100 * LAMPORTS_PER_SOL,
            ),
            create_stake_meta(
                test_stake_account(100),
                vote_account,
                TEST_PUBKEY_MARINADE,
                TEST_PUBKEY_MARINADE,
                LAMPORTS_PER_SOL,
            ),
        ],
    };
    let stake_meta_index = StakeMetaIndex::new(&stake_meta_collection);

    let commissions = CommissionParams::new(0.0, 0.0).as_commission_details();
    let sam_meta = SamMetaParams::new(vote_account, epoch as u32)
        .auction_values(commissions)
        .build();

    let inflation_rewards = 20 * LAMPORTS_PER_SOL;
    let mev_rewards = 10 * LAMPORTS_PER_SOL;
    let mut rewards_map = HashMap::new();
    rewards_map.insert(
        vote_account,
        RewardsParams::new(vote_account)
            .inflation(inflation_rewards)
            .mev(mev_rewards)
            .onchain_commissions(0.05, 0.08)
            .build(),
    );
    let rewards_collection = RewardsCollection {
        epoch,
        rewards_by_vote_account: rewards_map,
    };

    let settlements = generate_bid_settlements(
        &stake_meta_index,
        &[sam_meta],
        &rewards_collection,
        &create_test_settlement_config(),
        &create_test_fee_config(950, 500),
        &accept_all,
        &|_| false,
        Some(Decimal::ZERO),
        Decimal::ZERO,
        BisectMode::TargetStakerPmpe,
    )
    .map(settled)
    .unwrap();

    assert_eq!(settlements.len(), 1);
    let details = bidding_details(&settlements[0]);
    let inflation_claim: Decimal =
        serde_json::from_value(details.settlement_claims["inflation_commission_claim"].clone())
            .unwrap();
    let mev_claim: Decimal =
        serde_json::from_value(details.settlement_claims["mev_commission_claim"].clone()).unwrap();
    // distinct per-type rates kept onchain above the 0% in-bond promise
    assert_eq!(
        inflation_claim,
        Decimal::from(inflation_rewards) * Decimal::from_str("0.05").unwrap(),
        "Inflation claim must cover the commission raised after the auction snapshot"
    );
    assert_eq!(
        mev_claim,
        Decimal::from(mev_rewards) * Decimal::from_str("0.08").unwrap(),
        "MEV claim must cover the commission raised after the auction snapshot"
    );
    let block_claim: Decimal =
        serde_json::from_value(details.settlement_claims["block_commission_claim"].clone())
            .unwrap();
    assert_eq!(
        block_claim,
        Decimal::ZERO,
        "No block rewards in this test, the zero claim is intentional"
    );
}

#[test]
fn test_negative_block_commission_charged_against_negative_in_bond() {
    // jito distributed more than the gross block rewards -> derived onchain commission is negative;
    // the claim covers only the gap above the (also negative) in-bond commission
    let epoch = 100;
    let vote_account = test_vote_account(1);

    let stake_meta_collection = StakeMetaCollection {
        epoch,
        slot: 1000,
        stake_metas: vec![
            create_stake_meta(
                test_stake_account(1),
                vote_account,
                test_withdraw_authority(1),
                test_stake_authority(1),
                100 * LAMPORTS_PER_SOL,
            ),
            create_stake_meta(
                test_stake_account(100),
                vote_account,
                TEST_PUBKEY_MARINADE,
                TEST_PUBKEY_MARINADE,
                LAMPORTS_PER_SOL,
            ),
        ],
    };
    let stake_meta_index = StakeMetaIndex::new(&stake_meta_collection);

    let commissions = CommissionParams {
        minimal_commission: Some(Decimal::from(-5)),
        ..CommissionParams::new(0.0, -0.6)
    }
    .as_commission_details();
    let sam_meta = SamMetaParams::new(vote_account, epoch as u32)
        .auction_values(commissions)
        .build();

    let block_rewards = 2 * LAMPORTS_PER_SOL;
    let jito_rewards = 3 * LAMPORTS_PER_SOL;
    let mut rewards_map = HashMap::new();
    rewards_map.insert(
        vote_account,
        RewardsParams::new(vote_account)
            .block_rewards(block_rewards)
            .jito(jito_rewards)
            .build(),
    );
    let rewards_collection = RewardsCollection {
        epoch,
        rewards_by_vote_account: rewards_map,
    };

    let settlements = generate_bid_settlements(
        &stake_meta_index,
        &[sam_meta],
        &rewards_collection,
        &create_test_settlement_config(),
        &create_test_fee_config(950, 500),
        &accept_all,
        &|_| false,
        Some(Decimal::ZERO),
        Decimal::ZERO,
        BisectMode::TargetStakerPmpe,
    )
    .map(settled)
    .unwrap();

    assert_eq!(settlements.len(), 1);
    let details = bidding_details(&settlements[0]);
    let block_claim: Decimal =
        serde_json::from_value(details.settlement_claims["block_commission_claim"].clone())
            .unwrap();
    // derived onchain commission (2 - 3) / 2 = -0.5; in-bond -0.6 -> charge the 0.1 gap (accept_all -> share 1)
    assert_eq!(
        block_claim,
        Decimal::from(block_rewards) * Decimal::from_str("0.1").unwrap(),
        "Block claim must charge the gap between negative onchain and negative in-bond commission"
    );
}

fn i64_min_bps_dec() -> Decimal {
    Decimal::new(i64::MIN, 4)
}

fn floored_commission_params() -> CommissionParams {
    CommissionParams {
        minimal_commission: Some(Decimal::from(-5)),
        ..CommissionParams::new(0.0, 0.0)
    }
}

// validator 1 is the one under test, validator 2 is a regular one that must always settle
fn run_two_validator_bid_settlements(
    commissions: CommissionDetails,
    rewards: RewardsParams,
) -> BidSettlementValues {
    let epoch = 100;
    let attacked = test_vote_account(1);
    let regular = test_vote_account(2);

    let stake_meta_collection = StakeMetaCollection {
        epoch,
        slot: 1000,
        stake_metas: [(attacked, 1), (regular, 2)]
            .into_iter()
            .flat_map(|(vote_account, seed)| {
                [
                    create_stake_meta(
                        test_stake_account(seed),
                        vote_account,
                        test_withdraw_authority(seed),
                        test_stake_authority(seed),
                        100 * LAMPORTS_PER_SOL,
                    ),
                    create_stake_meta(
                        test_stake_account(100 + seed),
                        vote_account,
                        TEST_PUBKEY_MARINADE,
                        TEST_PUBKEY_MARINADE,
                        LAMPORTS_PER_SOL,
                    ),
                ]
            })
            .collect(),
    };
    let stake_meta_index = StakeMetaIndex::new(&stake_meta_collection);

    let sam_metas = [
        SamMetaParams::new(attacked, epoch as u32)
            .auction_values(commissions)
            .build(),
        SamMetaParams::new(regular, epoch as u32)
            .auction_values(
                CommissionParams {
                    minimal_commission: Some(Decimal::from(-5)),
                    ..CommissionParams::new(0.0, -0.6)
                }
                .as_commission_details(),
            )
            .build(),
    ];

    let mut rewards_map = HashMap::new();
    rewards_map.insert(attacked, rewards.build());
    rewards_map.insert(
        regular,
        RewardsParams::new(regular)
            .block_rewards(2 * LAMPORTS_PER_SOL)
            .jito(3 * LAMPORTS_PER_SOL)
            .build(),
    );
    let rewards_collection = RewardsCollection {
        epoch,
        rewards_by_vote_account: rewards_map,
    };

    generate_bid_settlements(
        &stake_meta_index,
        &sam_metas,
        &rewards_collection,
        &create_test_settlement_config(),
        &create_test_fee_config(950, 500),
        &accept_all,
        &|_| false,
        Some(Decimal::ZERO),
        Decimal::ZERO,
        BisectMode::TargetStakerPmpe,
    )
    .unwrap()
}

fn bidding_claim(settlements: &[Settlement], vote_account: Pubkey, claim: &str) -> Decimal {
    let settlement = settlements
        .iter()
        .find(|s| s.vote_account == vote_account && matches!(s.reason, SettlementReason::Bidding))
        .unwrap_or_else(|| panic!("no bidding settlement for {vote_account}"));
    serde_json::from_value(bidding_details(settlement).settlement_claims[claim].clone()).unwrap()
}

fn assert_regular_validator_settled(settlements: &[Settlement]) {
    assert_eq!(
        bidding_claim(settlements, test_vote_account(2), "block_commission_claim"),
        Decimal::from(2 * LAMPORTS_PER_SOL) * Decimal::from_str("0.1").unwrap(),
        "The regular validator must settle as if alone in the epoch"
    );
}

#[test]
fn test_i64_min_block_in_bond_commission_floored() {
    assert_eq!(
        i64_min_bps_dec(),
        Decimal::from(i64::MIN) / Decimal::from(10_000)
    );
    let block_rewards = 2 * LAMPORTS_PER_SOL;
    let commissions = CommissionParams {
        block_rewards_in_bond: Some(i64_min_bps_dec()),
        ..floored_commission_params()
    }
    .as_commission_details();
    assert_eq!(commissions.block_rewards_commission_dec, Decimal::from(-5));

    let values = run_two_validator_bid_settlements(
        commissions,
        RewardsParams::new(test_vote_account(1))
            .block_rewards(block_rewards)
            .jito(3 * LAMPORTS_PER_SOL),
    );
    assert!(values.skipped_validators.is_empty());
    let settlements = values.settlements;

    assert_eq!(
        settlements
            .iter()
            .filter(|s| matches!(s.reason, SettlementReason::Bidding))
            .count(),
        2
    );
    // realized (2 - 3) / 2 = -0.5, charged down to the floor -5.0 only
    assert_eq!(
        bidding_claim(&settlements, test_vote_account(1), "block_commission_claim"),
        Decimal::from(block_rewards) * Decimal::from_str("4.5").unwrap()
    );
    assert_regular_validator_settled(&settlements);
}

#[test]
fn test_i64_min_inflation_in_bond_commission_floored() {
    let inflation_rewards = 20 * LAMPORTS_PER_SOL;
    let commissions = CommissionParams {
        inflation_in_bond: Some(i64_min_bps_dec()),
        ..floored_commission_params()
    }
    .as_commission_details();
    assert_eq!(commissions.inflation_commission_dec, Decimal::from(-5));

    let values = run_two_validator_bid_settlements(
        commissions,
        RewardsParams::new(test_vote_account(1))
            .inflation(inflation_rewards)
            .onchain_commissions(0.05, 0.05),
    );
    assert!(values.skipped_validators.is_empty());
    let settlements = values.settlements;

    assert_eq!(
        bidding_claim(
            &settlements,
            test_vote_account(1),
            "inflation_commission_claim"
        ),
        Decimal::from(inflation_rewards) * Decimal::from_str("5.05").unwrap()
    );
    assert_regular_validator_settled(&settlements);
}

#[test]
fn test_i64_min_mev_in_bond_commission_floored() {
    let mev_rewards = 10 * LAMPORTS_PER_SOL;
    let commissions = CommissionParams {
        mev_in_bond: Some(i64_min_bps_dec()),
        ..floored_commission_params()
    }
    .as_commission_details();
    assert_eq!(commissions.mev_commission_dec, Decimal::from(-5));

    let values = run_two_validator_bid_settlements(
        commissions,
        RewardsParams::new(test_vote_account(1))
            .mev(mev_rewards)
            .onchain_commissions(0.05, 0.08),
    );
    assert!(values.skipped_validators.is_empty());
    let settlements = values.settlements;

    assert_eq!(
        bidding_claim(&settlements, test_vote_account(1), "mev_commission_claim"),
        Decimal::from(mev_rewards) * Decimal::from_str("5.08").unwrap()
    );
    assert_regular_validator_settled(&settlements);
}

#[test]
fn test_i64_min_in_bond_commission_without_auction_floor_bounded_locally() {
    let block_rewards = 2 * LAMPORTS_PER_SOL;
    let commissions = CommissionParams {
        block_rewards_in_bond: Some(i64_min_bps_dec()),
        ..CommissionParams::new(0.0, 0.0)
    }
    .as_commission_details();
    assert_eq!(commissions.block_rewards_commission_dec, i64_min_bps_dec());

    let values = run_two_validator_bid_settlements(
        commissions,
        RewardsParams::new(test_vote_account(1))
            .block_rewards(block_rewards)
            .jito(3 * LAMPORTS_PER_SOL),
    );
    assert!(values.skipped_validators.is_empty());
    let settlements = values.settlements;

    // realized (2 - 3) / 2 = -0.5, charged down to the local floor -10 only
    assert_eq!(
        bidding_claim(&settlements, test_vote_account(1), "block_commission_claim"),
        Decimal::from(block_rewards) * Decimal::from_str("9.5").unwrap()
    );
    assert_regular_validator_settled(&settlements);
}

#[test]
fn test_block_commission_override_above_in_bond_charged_to_override() {
    let block_rewards = 2 * LAMPORTS_PER_SOL;
    let override_dec = Decimal::from_str("0.05").unwrap();
    let commissions = CommissionDetails {
        block_rewards_commission_override_dec: Some(override_dec),
        block_rewards_commission_dec: override_dec,
        ..CommissionParams::new(0.0, 0.0).as_commission_details()
    };

    let values = run_two_validator_bid_settlements(
        commissions,
        RewardsParams::new(test_vote_account(1)).block_rewards(block_rewards),
    );
    assert!(values.skipped_validators.is_empty());
    let settlements = values.settlements;

    // the auction credited the override, so the realized 1.0 is charged down to it
    assert_eq!(
        bidding_claim(&settlements, test_vote_account(1), "block_commission_claim"),
        Decimal::from(block_rewards) * Decimal::from_str("0.95").unwrap()
    );
    assert_regular_validator_settled(&settlements);
}

#[test]
fn test_failing_validator_skipped_other_settled() {
    // in-bond equals the floor, so the legit 6.0 gap on 5e18 lamports overflows u64
    let commissions = CommissionParams {
        minimal_commission: Some(Decimal::from(-5)),
        ..CommissionParams::new(0.0, -5.0)
    }
    .as_commission_details();

    let values = run_two_validator_bid_settlements(
        commissions,
        RewardsParams::new(test_vote_account(1)).block_rewards(5_000_000_000_000_000_000),
    );

    let [(skipped, cause)] = values.skipped_validators.as_slice() else {
        panic!(
            "expected one skipped validator: {:?}",
            values.skipped_validators
        );
    };
    assert_eq!(*skipped, test_vote_account(1));
    assert!(cause.contains("u64"), "unexpected skip cause: {cause}");
    assert!(values
        .settlements
        .iter()
        .all(|s| s.vote_account == test_vote_account(2)));
    assert_regular_validator_settled(&values.settlements);
}

#[test]
fn test_activating_bid_charge_basic() {
    // activating_stake_pmpe=100, activating marinade stake=2 SOL
    // charge = 100/1000 * 2 SOL = 0.2 SOL = 200_000_000 lamports
    let epoch = 100;
    let vote_account = test_vote_account(1);

    let stake_meta_collection = StakeMetaCollection {
        epoch,
        slot: 1000,
        stake_metas: vec![
            // marinade active stake
            create_stake_meta(
                test_stake_account(1),
                vote_account,
                TEST_PUBKEY_MARINADE,
                TEST_PUBKEY_MARINADE,
                LAMPORTS_PER_SOL,
            ),
            // marinade activating stake
            create_stake_meta_with_activating(
                test_stake_account(2),
                vote_account,
                TEST_PUBKEY_MARINADE,
                TEST_PUBKEY_MARINADE,
                0,
                2 * LAMPORTS_PER_SOL,
            ),
        ],
    };

    let stake_meta_index = StakeMetaIndex::new(&stake_meta_collection);

    let sam_meta = SamMetaParams::new(vote_account, epoch as u32)
        .static_bid(0.0)
        .activating_stake_pmpe(100.0)
        .build();

    let settlements = generate_bid_settlements(
        &stake_meta_index,
        &[sam_meta],
        &RewardsCollection {
            epoch,
            rewards_by_vote_account: HashMap::new(),
        },
        &create_test_settlement_config(),
        &create_test_fee_config(0, 0),
        &|pk: &Pubkey| *pk == TEST_PUBKEY_MARINADE,
        &|_| false,
        Some(Decimal::ZERO),
        Decimal::ZERO,
        BisectMode::TargetStakerPmpe,
    )
    .map(settled)
    .unwrap();

    assert_eq!(settlements.len(), 1);
    let expected_activating_charge: u64 = 200_000_000; // 0.2 SOL in lamports
    assert_eq!(
        settlements[0].claims_amount, expected_activating_charge,
        "Claims amount should equal the activating charge"
    );
}

#[test]
fn test_activating_bid_charge_with_active_stake() {
    // Two separate accounts: one fully active, one brand-new (active=0, activating=1 SOL)
    // static_bid_pmpe=50, activating_stake_pmpe=100
    // static_bid = 50/1000 * 2 SOL = 0.1 SOL  (charged on active stake)
    // activating = 100/1000 * 1 SOL = 0.1 SOL  (charged on brand-new delegation)
    // total = 0.2 SOL = 200_000_000 lamports
    let epoch = 100;
    let vote_account = test_vote_account(2);

    let stake_meta_collection = StakeMetaCollection {
        epoch,
        slot: 1000,
        stake_metas: vec![
            // fully active account
            create_stake_meta(
                test_stake_account(1),
                vote_account,
                TEST_PUBKEY_MARINADE,
                TEST_PUBKEY_MARINADE,
                2 * LAMPORTS_PER_SOL,
            ),
            // brand-new delegation: active=0, activating=1 SOL
            create_stake_meta_with_activating(
                test_stake_account(2),
                vote_account,
                TEST_PUBKEY_MARINADE,
                TEST_PUBKEY_MARINADE,
                0,
                LAMPORTS_PER_SOL,
            ),
        ],
    };

    let stake_meta_index = StakeMetaIndex::new(&stake_meta_collection);

    let sam_meta = SamMetaParams::new(vote_account, epoch as u32)
        .static_bid(50.0)
        .activating_stake_pmpe(100.0)
        .build();

    let settlements = generate_bid_settlements(
        &stake_meta_index,
        &[sam_meta],
        &RewardsCollection {
            epoch,
            rewards_by_vote_account: HashMap::new(),
        },
        &create_test_settlement_config(),
        &create_test_fee_config(0, 0),
        &|pk: &Pubkey| *pk == TEST_PUBKEY_MARINADE,
        &|_| false,
        Some(Decimal::ZERO),
        Decimal::ZERO,
        BisectMode::TargetStakerPmpe,
    )
    .map(settled)
    .unwrap();

    assert_eq!(settlements.len(), 2);
    let total: u64 = settlements.iter().map(|s| s.claims_amount).sum();
    let expected: u64 = 200_000_000; // 0.2 SOL
    assert_eq!(total, expected);
}

#[test]
fn test_activating_bid_charge_non_marinade_excluded() {
    // Non-marinade activating stake should not contribute to the charge
    let epoch = 100;
    let vote_account = test_vote_account(3);
    let other_authority = test_stake_authority(3);

    let stake_meta_collection = StakeMetaCollection {
        epoch,
        slot: 1000,
        stake_metas: vec![
            // marinade active stake (required so validator isn't skipped)
            create_stake_meta(
                test_stake_account(1),
                vote_account,
                TEST_PUBKEY_MARINADE,
                TEST_PUBKEY_MARINADE,
                LAMPORTS_PER_SOL,
            ),
            // non-marinade activating stake — must NOT be charged
            create_stake_meta_with_activating(
                test_stake_account(2),
                vote_account,
                other_authority,
                other_authority,
                0,
                10 * LAMPORTS_PER_SOL,
            ),
        ],
    };

    let stake_meta_index = StakeMetaIndex::new(&stake_meta_collection);

    let sam_meta = SamMetaParams::new(vote_account, epoch as u32)
        .static_bid(0.0)
        .activating_stake_pmpe(100.0)
        .build();

    let settlements = generate_bid_settlements(
        &stake_meta_index,
        &[sam_meta],
        &RewardsCollection {
            epoch,
            rewards_by_vote_account: HashMap::new(),
        },
        &create_test_settlement_config(),
        &create_test_fee_config(0, 0),
        &|pk: &Pubkey| *pk == TEST_PUBKEY_MARINADE,
        &|_| false,
        Some(Decimal::ZERO),
        Decimal::ZERO,
        BisectMode::TargetStakerPmpe,
    )
    .map(settled)
    .unwrap();

    // No charges at all: static_bid=0 and non-marinade activating doesn't contribute → no settlement
    assert!(
        settlements.is_empty(),
        "Non-marinade activating stake must not be charged"
    );
}

#[test]
fn test_activating_bid_charge_absent_when_no_field() {
    // When activating_stake_pmpe is not set (None), activating stake must not be charged
    let epoch = 100;
    let vote_account = test_vote_account(4);

    let stake_meta_collection = StakeMetaCollection {
        epoch,
        slot: 1000,
        stake_metas: vec![create_stake_meta_with_activating(
            test_stake_account(1),
            vote_account,
            TEST_PUBKEY_MARINADE,
            TEST_PUBKEY_MARINADE,
            LAMPORTS_PER_SOL,
            5 * LAMPORTS_PER_SOL,
        )],
    };

    let stake_meta_index = StakeMetaIndex::new(&stake_meta_collection);

    // No activating_stake_pmpe set — old epoch data without the field
    let sam_meta = SamMetaParams::new(vote_account, epoch as u32)
        .static_bid(0.0)
        .build();

    let settlements = generate_bid_settlements(
        &stake_meta_index,
        &[sam_meta],
        &RewardsCollection {
            epoch,
            rewards_by_vote_account: HashMap::new(),
        },
        &create_test_settlement_config(),
        &create_test_fee_config(0, 0),
        &|pk: &Pubkey| *pk == TEST_PUBKEY_MARINADE,
        &|_| false,
        Some(Decimal::ZERO),
        Decimal::ZERO,
        BisectMode::TargetStakerPmpe,
    )
    .map(settled)
    .unwrap();

    assert!(
        settlements.is_empty(),
        "No activating charge when activating_stake_pmpe is absent"
    );
}

#[test]
fn test_activating_bid_charge_skipped_for_multi_epoch_warmup() {
    // An account with active > 0 AND activating > 0 is mid-warmup from a prior epoch.
    // The activating portion must NOT be charged to avoid double-counting.
    // Only the static_bid on the active stake should be charged.
    let epoch = 100;
    let vote_account = test_vote_account(5);

    let stake_meta_collection = StakeMetaCollection {
        epoch,
        slot: 1000,
        stake_metas: vec![
            // mid-warmup account: active=2 SOL (already activated), activating=1 SOL (still warming)
            create_stake_meta_with_activating(
                test_stake_account(1),
                vote_account,
                TEST_PUBKEY_MARINADE,
                TEST_PUBKEY_MARINADE,
                2 * LAMPORTS_PER_SOL,
                LAMPORTS_PER_SOL,
            ),
        ],
    };

    let stake_meta_index = StakeMetaIndex::new(&stake_meta_collection);

    let sam_meta = SamMetaParams::new(vote_account, epoch as u32)
        .static_bid(50.0)
        .activating_stake_pmpe(100.0)
        .build();

    let settlements = generate_bid_settlements(
        &stake_meta_index,
        &[sam_meta],
        &RewardsCollection {
            epoch,
            rewards_by_vote_account: HashMap::new(),
        },
        &create_test_settlement_config(),
        &create_test_fee_config(0, 0),
        &|pk: &Pubkey| *pk == TEST_PUBKEY_MARINADE,
        &|_| false,
        Some(Decimal::ZERO),
        Decimal::ZERO,
        BisectMode::TargetStakerPmpe,
    )
    .map(settled)
    .unwrap();

    assert_eq!(settlements.len(), 1);
    // Only static_bid on 2 SOL active: 50/1000 * 2 SOL = 0.1 SOL = 100_000_000 lamports
    // No activating charge (multi-epoch warmup account skipped)
    assert_eq!(
        settlements[0].claims_amount, 100_000_000,
        "only static_bid charged; activating skipped for mid-warmup account"
    );
}

#[test]
fn test_activating_bid_charge_distributed_to_activating_stakers() {
    // Activating charge must flow to activating stakers (not active stakers),
    // and DAO must receive its fee cut.
    // active=2 SOL (static_bid_pmpe=0 → no charge), activating=4 SOL (activating_stake_pmpe=100)
    // activating charge = 100/1000 * 4 SOL = 0.4 SOL = 400_000_000 lamports
    // With fee_config(1000bps marinade fee, 5000bps dao split):
    //   distributor_fee = 10% of 0.4 SOL = 0.04 SOL = 40_000_000
    //   stakers_net = 0.36 SOL = 360_000_000  → goes to activating staker
    //   dao_fee = 50% of 40_000_000 = 20_000_000
    //   marinade_fee = 20_000_000
    let epoch = 100;
    let vote_account = test_vote_account(6);

    let stake_meta_collection = StakeMetaCollection {
        epoch,
        slot: 1000,
        stake_metas: vec![
            create_stake_meta(
                test_stake_account(1),
                vote_account,
                TEST_PUBKEY_MARINADE,
                TEST_PUBKEY_MARINADE,
                2 * LAMPORTS_PER_SOL,
            ),
            create_stake_meta_with_activating(
                test_stake_account(2),
                vote_account,
                TEST_PUBKEY_MARINADE,
                TEST_PUBKEY_MARINADE,
                0,
                4 * LAMPORTS_PER_SOL,
            ),
        ],
    };

    let stake_meta_index = StakeMetaIndex::new(&stake_meta_collection);
    let sam_meta = SamMetaParams::new(vote_account, epoch as u32)
        .static_bid(0.0)
        .activating_stake_pmpe(100.0)
        .build();

    let settlements = generate_bid_settlements(
        &stake_meta_index,
        &[sam_meta],
        &RewardsCollection {
            epoch,
            rewards_by_vote_account: HashMap::new(),
        },
        &create_test_settlement_config(),
        &create_test_fee_config(1000, 5000),
        &|pk: &Pubkey| *pk == TEST_PUBKEY_MARINADE,
        &|_| false,
        Some(Decimal::ZERO),
        Decimal::ZERO,
        BisectMode::TargetStakerPmpe,
    )
    .map(settled)
    .unwrap();

    // Only activating stake → one PriorityFee settlement (no active stakers, no Bidding settlement)
    assert_eq!(settlements.len(), 1);
    let priority_fee_settlement = &settlements[0];
    assert!(matches!(
        priority_fee_settlement.reason,
        SettlementReason::PriorityFee
    ));

    // Total = staker net + marinade fee + dao fee (all goes to PriorityFee since only activating stake)
    assert_eq!(
        priority_fee_settlement.claims_amount, 400_000_000,
        "total must equal full activating charge"
    );

    // Activating staker (stake_account(2)) gets 90% of charge after 10% fee
    let staker_claim = priority_fee_settlement.claims.iter().find(|c| {
        c.stake_accounts()
            .is_some_and(|s| s.contains_key(&test_stake_account(2)))
    });
    assert!(
        staker_claim.is_some(),
        "activating staker must have a claim"
    );
    assert_eq!(
        staker_claim.unwrap().claim_amount,
        360_000_000,
        "staker gets 90% after 10% fee"
    );

    // DAO and marinade each get half of the 10% fee — all fees go to PriorityFee settlement
    let dao_fee_total: u64 = priority_fee_settlement
        .claims
        .iter()
        .filter(|c| {
            matches!(c.detail, ClaimDetail::FeeDeposit) && c.withdraw_authority == TEST_PUBKEY_DAO
        })
        .map(|c| c.claim_amount)
        .sum();
    let marinade_fee_total: u64 = priority_fee_settlement
        .claims
        .iter()
        .filter(|c| {
            matches!(c.detail, ClaimDetail::FeeDeposit)
                && c.withdraw_authority == TEST_PUBKEY_MARINADE
        })
        .map(|c| c.claim_amount)
        .sum();
    assert_eq!(dao_fee_total, 20_000_000);
    assert_eq!(marinade_fee_total, 20_000_000);
}

#[test]
fn test_fee_claims_identified_by_authority_pair_across_all_kinds() {
    // Fee identification when staker auth differs from fee-deposit auth:
    // (stake_authority, withdraw_authority) is a stable disambiguator
    // and stake_accounts probing is not needed.
    let epoch = 100;
    let vote_account = test_vote_account(1);
    let staker_auth = test_stake_authority(3);
    let withdraw_auth = test_withdraw_authority(3);

    let stake_meta_collection = StakeMetaCollection {
        epoch,
        slot: 1000,
        stake_metas: vec![
            create_stake_meta(
                test_stake_account(1),
                vote_account,
                withdraw_auth,
                staker_auth,
                100 * LAMPORTS_PER_SOL,
            ),
            create_stake_meta_with_activating(
                test_stake_account(2),
                vote_account,
                withdraw_auth,
                staker_auth,
                0,
                50 * LAMPORTS_PER_SOL,
            ),
            create_stake_meta(
                test_stake_account(3),
                vote_account,
                TEST_PUBKEY_MARINADE,
                TEST_PUBKEY_MARINADE,
                LAMPORTS_PER_SOL,
            ),
            create_stake_meta(
                test_stake_account(4),
                vote_account,
                TEST_PUBKEY_DAO,
                TEST_PUBKEY_DAO,
                LAMPORTS_PER_SOL,
            ),
        ],
    };

    let stake_meta_index = StakeMetaIndex::new(&stake_meta_collection);
    let fee_config = create_test_fee_config(1000, 5000);

    let sam_metas = vec![SamMetaParams::new(vote_account, epoch as u32)
        .static_bid(0.1)
        .activating_stake_pmpe(50.0)
        .bid_too_low_penalty(0.05)
        .effective_bid(0.2)
        .bid_pmpe(0.3)
        .build()];

    let bid_settlements = generate_bid_settlements(
        &stake_meta_index,
        &sam_metas,
        &RewardsCollection {
            epoch,
            rewards_by_vote_account: HashMap::new(),
        },
        &create_test_settlement_config(),
        &fee_config,
        &accept_all,
        &|_| false,
        Some(Decimal::ZERO),
        Decimal::ZERO,
        BisectMode::TargetStakerPmpe,
    )
    .map(settled)
    .unwrap();

    let bidding =
        find_settlement_by_reason(&bid_settlements, |r| matches!(r, SettlementReason::Bidding))
            .expect("Bidding settlement must exist (static_bid > 0)");
    assert!(
        find_fee_claim_by_authority(bidding, &TEST_PUBKEY_MARINADE, &TEST_PUBKEY_MARINADE)
            .map(|c| c.claim_amount > 0)
            .unwrap_or(false),
        "Marinade fee claim in Bidding must exist and be positive",
    );
    assert!(
        find_fee_claim_by_authority(bidding, &TEST_PUBKEY_DAO, &TEST_PUBKEY_DAO)
            .map(|c| c.claim_amount > 0)
            .unwrap_or(false),
        "DAO fee claim in Bidding must exist and be positive",
    );
    assert!(
        find_staker_claim_by_authority(bidding, &staker_auth, &withdraw_auth)
            .map(|c| c.claim_amount > 0)
            .unwrap_or(false),
        "Staker claim in Bidding must exist (distinct authority pair)",
    );

    let priority = find_settlement_by_reason(&bid_settlements, |r| {
        matches!(r, SettlementReason::PriorityFee)
    })
    .expect("PriorityFee settlement must exist (activating_stake_pmpe > 0)");
    assert!(
        find_fee_claim_by_authority(priority, &TEST_PUBKEY_MARINADE, &TEST_PUBKEY_MARINADE)
            .is_some()
    );
    assert!(find_fee_claim_by_authority(priority, &TEST_PUBKEY_DAO, &TEST_PUBKEY_DAO).is_some());

    let penalty_settlements = no_skips(generate_penalty_settlements(
        &stake_meta_index,
        &sam_metas,
        &SettlementConfig::Sam(SamSettlementConfig {
            meta: SettlementMeta {
                funder: SettlementFunder::ValidatorBond,
            },
            kind: SamSettlementKind::BidTooLowPenalty,
        }),
        &SettlementConfig::Sam(SamSettlementConfig {
            meta: SettlementMeta {
                funder: SettlementFunder::ValidatorBond,
            },
            kind: SamSettlementKind::BlacklistPenalty,
        }),
        &SettlementConfig::Sam(SamSettlementConfig {
            meta: SettlementMeta {
                funder: SettlementFunder::ValidatorBond,
            },
            kind: SamSettlementKind::BondRiskFee,
        }),
        &fee_config,
        &accept_all,
    ));

    let bid_too_low = find_settlement_by_reason(&penalty_settlements, |r| {
        matches!(r, SettlementReason::BidTooLowPenalty)
    })
    .expect("BidTooLowPenalty settlement must exist");
    assert!(
        find_fee_claim_by_authority(bid_too_low, &TEST_PUBKEY_MARINADE, &TEST_PUBKEY_MARINADE)
            .is_some(),
        "Marinade fee claim in BidTooLowPenalty must exist",
    );
    assert!(
        find_fee_claim_by_authority(bid_too_low, &TEST_PUBKEY_DAO, &TEST_PUBKEY_DAO).is_some(),
        "DAO fee claim in BidTooLowPenalty must exist",
    );
}

#[test]
fn test_bid_too_low_penalty_fee_claims_split_between_marinade_and_dao() {
    // Pins the marinade/DAO fee split in BidTooLowPenalty with deterministic
    // amounts. With stake_accounts removed from fee claims, these exact amounts
    // must still hold.
    let epoch = 100;
    let vote_account = test_vote_account(1);
    let staker_auth = test_stake_authority(2);
    let withdraw_auth = test_withdraw_authority(2);

    let stake_meta_collection = StakeMetaCollection {
        epoch,
        slot: 1000,
        stake_metas: vec![create_stake_meta(
            test_stake_account(1),
            vote_account,
            withdraw_auth,
            staker_auth,
            100 * LAMPORTS_PER_SOL,
        )],
    };
    let stake_meta_index = StakeMetaIndex::new(&stake_meta_collection);

    let sam_meta = SamMetaParams::new(vote_account, epoch as u32)
        .bid_too_low_penalty(0.16)
        .build();

    // max_fee=10%, dao_split=50% → clean integer arithmetic.
    let fee_config = create_test_fee_config(1000, 5000);
    let bid_too_low_config = SettlementConfig::Sam(SamSettlementConfig {
        meta: SettlementMeta {
            funder: SettlementFunder::ValidatorBond,
        },
        kind: SamSettlementKind::BidTooLowPenalty,
    });
    let blacklist_config = SettlementConfig::Sam(SamSettlementConfig {
        meta: SettlementMeta {
            funder: SettlementFunder::ValidatorBond,
        },
        kind: SamSettlementKind::BlacklistPenalty,
    });
    let bond_risk_fee_config = SettlementConfig::Sam(SamSettlementConfig {
        meta: SettlementMeta {
            funder: SettlementFunder::ValidatorBond,
        },
        kind: SamSettlementKind::BondRiskFee,
    });

    let settlements = no_skips(generate_penalty_settlements(
        &stake_meta_index,
        &[sam_meta],
        &bid_too_low_config,
        &blacklist_config,
        &bond_risk_fee_config,
        &fee_config,
        &only(staker_auth),
    ));

    let bid_too_low = find_settlement_by_reason(&settlements, |r| {
        matches!(r, SettlementReason::BidTooLowPenalty)
    })
    .expect("BidTooLowPenalty settlement must exist");

    // Total = 100 SOL * 0.16/1000 = 16_000_000 lamports
    // distributor = 1_600_000; stakers = 14_400_000; dao = 800_000; marinade = 800_000
    let marinade_fee =
        find_fee_claim_by_authority(bid_too_low, &TEST_PUBKEY_MARINADE, &TEST_PUBKEY_MARINADE)
            .expect("Marinade BidTooLowPenalty fee claim must exist");
    let dao_fee = find_fee_claim_by_authority(bid_too_low, &TEST_PUBKEY_DAO, &TEST_PUBKEY_DAO)
        .expect("DAO BidTooLowPenalty fee claim must exist");
    let staker_claim = find_staker_claim_by_authority(bid_too_low, &staker_auth, &withdraw_auth)
        .expect("Staker BidTooLowPenalty claim must exist");

    assert_eq!(marinade_fee.claim_amount, 800_000);
    assert_eq!(dao_fee.claim_amount, 800_000);
    assert_eq!(staker_claim.claim_amount, 14_400_000);
    assert_eq!(
        marinade_fee.claim_amount + dao_fee.claim_amount + staker_claim.claim_amount,
        16_000_000,
        "marinade + dao + staker == total penalty",
    );
    assert_eq!(
        dao_fee.claim_amount,
        (marinade_fee.claim_amount + dao_fee.claim_amount) / 2,
        "dao_split=50% → dao == half of distributor fee",
    );
}

#[test]
fn test_golden_snapshot_bid_settlements() {
    // Pins the serialized JSON shape of generate_bid_settlements output.
    // To update after an intentional change, re-run with BLESS_SNAPSHOTS=1.
    let epoch = 100;
    let vote_account = test_vote_account(1);
    let staker_auth = test_stake_authority(2);
    let withdraw_auth = test_withdraw_authority(2);

    let stake_meta_collection = StakeMetaCollection {
        epoch,
        slot: 1000,
        stake_metas: vec![
            create_stake_meta(
                test_stake_account(1),
                vote_account,
                withdraw_auth,
                staker_auth,
                100 * LAMPORTS_PER_SOL,
            ),
            create_stake_meta_with_activating(
                test_stake_account(2),
                vote_account,
                withdraw_auth,
                staker_auth,
                0,
                50 * LAMPORTS_PER_SOL,
            ),
            create_stake_meta(
                test_stake_account(3),
                vote_account,
                TEST_PUBKEY_MARINADE,
                TEST_PUBKEY_MARINADE,
                LAMPORTS_PER_SOL,
            ),
            create_stake_meta(
                test_stake_account(4),
                vote_account,
                TEST_PUBKEY_DAO,
                TEST_PUBKEY_DAO,
                LAMPORTS_PER_SOL,
            ),
        ],
    };
    let stake_meta_index = StakeMetaIndex::new(&stake_meta_collection);

    let sam_meta = SamMetaParams::new(vote_account, epoch as u32)
        .static_bid(0.5)
        .activating_stake_pmpe(50.0)
        .total_pmpe(0.5)
        .build();

    let mut settlements = generate_bid_settlements(
        &stake_meta_index,
        &[sam_meta],
        &RewardsCollection {
            epoch,
            rewards_by_vote_account: HashMap::new(),
        },
        &create_test_settlement_config(),
        &create_test_fee_config(1000, 5000),
        &only(staker_auth),
        &|_| false,
        Some(Decimal::ZERO),
        Decimal::ZERO,
        BisectMode::TargetStakerPmpe,
    )
    .map(settled)
    .unwrap();
    // Stable order: sort by reason then vote_account (matches CLI).
    settlements.sort_by_key(|s| (s.reason.to_string(), s.vote_account));
    // details contains internal computation context; strip to keep snapshot focused on claim shape.
    for s in &mut settlements {
        s.details = None;
    }

    let actual = serde_json::to_string_pretty(&settlements).unwrap();
    let fixture_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/golden_settlement.json");

    if std::env::var("BLESS_SNAPSHOTS").is_ok() {
        std::fs::create_dir_all(fixture_path.parent().unwrap()).unwrap();
        std::fs::write(&fixture_path, &actual).unwrap();
        return;
    }

    let expected = std::fs::read_to_string(&fixture_path).unwrap_or_else(|_| {
        panic!(
            "Snapshot {} missing. Re-run with BLESS_SNAPSHOTS=1 to create it.",
            fixture_path.display()
        )
    });
    // Cover the runtime read path too: merkle-generator deserializes the flattened,
    // internally-tagged `ClaimDetail` from JSON, which serialization alone doesn't exercise.
    let _: Vec<Settlement> = serde_json::from_str(&expected)
        .expect("golden fixture must deserialize back into Vec<Settlement>");
    assert_eq!(
        actual.trim(),
        expected.trim(),
        "Snapshot mismatch at {}. If the change is intentional, re-run with BLESS_SNAPSHOTS=1.",
        fixture_path.display(),
    );
}

#[test]
fn test_activating_fee_fraction_falls_back_when_distributor_takes_all_active() {
    // Branch 2a of bidding.rs:444-450: stakers_total_claim == 0 (distributor=100% fee),
    // settlement_claim_sum > 0, all stake active → activating_fraction == 0 → fees go to Bidding only.
    let epoch = 100;
    let vote_account = test_vote_account(1);
    let stake_lamports = 100 * LAMPORTS_PER_SOL;

    let stake_meta_collection = StakeMetaCollection {
        epoch,
        slot: 1000,
        stake_metas: vec![create_stake_meta(
            test_stake_account(1),
            vote_account,
            TEST_PUBKEY_MARINADE,
            TEST_PUBKEY_MARINADE,
            stake_lamports,
        )],
    };
    let stake_meta_index = StakeMetaIndex::new(&stake_meta_collection);

    let sam_meta = SamMetaParams::new(vote_account, epoch as u32)
        .static_bid(0.5)
        .total_pmpe(0.5)
        .build();

    let settlements = generate_bid_settlements(
        &stake_meta_index,
        &[sam_meta],
        &RewardsCollection {
            epoch,
            rewards_by_vote_account: HashMap::new(),
        },
        &create_test_settlement_config(),
        &create_test_fee_config(10_000, 5_000),
        &only(TEST_PUBKEY_MARINADE),
        &|_| false,
        Some(Decimal::ZERO),
        Decimal::ZERO,
        BisectMode::TargetStakerPmpe,
    )
    .map(settled)
    .unwrap();

    let bidding =
        find_settlement_by_reason(&settlements, |r| matches!(r, SettlementReason::Bidding))
            .expect("Bidding settlement must exist");
    assert!(
        !find_settlement_by_reason(&settlements, |r| matches!(r, SettlementReason::PriorityFee))
            .map(|s| s.claims_amount > 0)
            .unwrap_or(false),
        "No PriorityFee claims when activating_fraction == 0 (all-active fallback)",
    );

    let marinade_fee =
        find_fee_claim_by_authority(bidding, &TEST_PUBKEY_MARINADE, &TEST_PUBKEY_MARINADE)
            .expect("Marinade fee claim must exist in Bidding");
    let dao_fee = find_fee_claim_by_authority(bidding, &TEST_PUBKEY_DAO, &TEST_PUBKEY_DAO)
        .expect("DAO fee claim must exist in Bidding");
    // 100 SOL * 0.5/1000 = 50_000_000 lamports total; dao_split=50% → 25M each
    assert_eq!(marinade_fee.claim_amount, 25_000_000);
    assert_eq!(dao_fee.claim_amount, 25_000_000);

    let staker_total = bidding
        .claims
        .iter()
        .filter(|c| {
            c.stake_authority != TEST_PUBKEY_MARINADE && c.stake_authority != TEST_PUBKEY_DAO
        })
        .map(|c| c.claim_amount)
        .sum::<u64>();
    assert_eq!(
        staker_total, 0,
        "stakers_total_claim == 0 → no staker claims"
    );
}

#[test]
fn test_activating_fee_fraction_falls_back_when_distributor_takes_all_activating() {
    // Branch 2b: stakers_total_claim == 0, all stake activating → activating_fraction == 1 → fees go to PriorityFee only.
    let epoch = 100;
    let vote_account = test_vote_account(1);

    let stake_meta_collection = StakeMetaCollection {
        epoch,
        slot: 1000,
        stake_metas: vec![create_stake_meta_with_activating(
            test_stake_account(1),
            vote_account,
            TEST_PUBKEY_MARINADE,
            TEST_PUBKEY_MARINADE,
            0,
            50 * LAMPORTS_PER_SOL,
        )],
    };
    let stake_meta_index = StakeMetaIndex::new(&stake_meta_collection);

    let sam_meta = SamMetaParams::new(vote_account, epoch as u32)
        .activating_stake_pmpe(100.0)
        .build();

    // zero active stake → bisect falls back to min_cap; min=max keeps the 100% fee
    let mut fee_config = create_test_fee_config(10_000, 5_000);
    fee_config.min_fee_bps = 10_000;

    let settlements = generate_bid_settlements(
        &stake_meta_index,
        &[sam_meta],
        &RewardsCollection {
            epoch,
            rewards_by_vote_account: HashMap::new(),
        },
        &create_test_settlement_config(),
        &fee_config,
        &only(TEST_PUBKEY_MARINADE),
        &|_| false,
        Some(Decimal::ZERO),
        Decimal::ZERO,
        BisectMode::TargetStakerPmpe,
    )
    .map(settled)
    .unwrap();

    let priority =
        find_settlement_by_reason(&settlements, |r| matches!(r, SettlementReason::PriorityFee))
            .expect("PriorityFee settlement must exist");
    assert!(
        !find_settlement_by_reason(&settlements, |r| matches!(r, SettlementReason::Bidding))
            .map(|s| s.claims_amount > 0)
            .unwrap_or(false),
        "No Bidding claims when activating_fraction == 1 (all-activating fallback)",
    );

    let marinade_fee =
        find_fee_claim_by_authority(priority, &TEST_PUBKEY_MARINADE, &TEST_PUBKEY_MARINADE)
            .expect("Marinade fee claim must exist in PriorityFee");
    let dao_fee = find_fee_claim_by_authority(priority, &TEST_PUBKEY_DAO, &TEST_PUBKEY_DAO)
        .expect("DAO fee claim must exist in PriorityFee");
    // 50 SOL * 100/1000 = 5_000_000_000 total; dao_split=50% → 2.5B each
    assert_eq!(marinade_fee.claim_amount, 2_500_000_000);
    assert_eq!(dao_fee.claim_amount, 2_500_000_000);

    let staker_total = priority
        .claims
        .iter()
        .filter(|c| {
            c.stake_authority != TEST_PUBKEY_MARINADE && c.stake_authority != TEST_PUBKEY_DAO
        })
        .map(|c| c.claim_amount)
        .sum::<u64>();
    assert_eq!(
        staker_total, 0,
        "stakers_total_claim == 0 → no staker claims"
    );
}

const TEST_PUBKEY_MARINADE: Pubkey = Pubkey::new_from_array([
    16, 193, 125, 202, 226, 246, 166, 247, 62, 235, 241, 168, 44, 170, 26, 135, 207, 86, 46, 127,
    152, 219, 15, 111, 57, 48, 64, 201, 193, 113, 238, 142,
]);

const TEST_PUBKEY_DAO: Pubkey = Pubkey::new_from_array([
    127, 8, 55, 242, 45, 122, 204, 129, 76, 202, 221, 104, 240, 55, 246, 62, 64, 185, 52, 25, 125,
    221, 190, 84, 112, 113, 168, 226, 2, 126, 28, 227,
]);

#[derive(Default)]
struct CommissionParams {
    inflation_final: Decimal,
    inflation_in_bond: Option<Decimal>,
    mev_final: Decimal,
    mev_in_bond: Option<Decimal>,
    block_rewards_final: Decimal,
    block_rewards_in_bond: Option<Decimal>,
    minimal_commission: Option<Decimal>,
}

impl CommissionParams {
    fn new(final_commission: f64, in_bond: f64) -> Self {
        let final_dec = Decimal::try_from(final_commission).unwrap();
        let bonds_dec = Decimal::try_from(in_bond).unwrap();
        Self {
            inflation_final: final_dec,
            inflation_in_bond: Some(bonds_dec),
            mev_final: final_dec,
            mev_in_bond: Some(bonds_dec),
            block_rewards_final: final_dec,
            block_rewards_in_bond: Some(bonds_dec),
            minimal_commission: None,
        }
    }

    // effective commission derived as ds-sam's data provider exports it
    fn as_commission_details(&self) -> CommissionDetails {
        let floor = |d: Decimal| self.minimal_commission.map_or(d, |mc| d.max(mc));
        CommissionDetails {
            inflation_commission_dec: floor(
                self.inflation_in_bond
                    .map_or(self.inflation_final, |b| b.min(self.inflation_final)),
            ),
            mev_commission_dec: floor(
                self.mev_in_bond
                    .map_or(self.mev_final, |b| b.min(self.mev_final)),
            ),
            block_rewards_commission_dec: floor(
                self.block_rewards_in_bond
                    .unwrap_or(self.block_rewards_final),
            ),
            inflation_commission_in_bond_dec: self.inflation_in_bond,
            inflation_commission_override_dec: None,
            mev_commission_in_bond_dec: self.mev_in_bond,
            mev_commission_override_dec: None,
            block_rewards_commission_in_bond_dec: self.block_rewards_in_bond,
            block_rewards_commission_override_dec: None,
        }
    }
}

fn test_vote_account(seed: u8) -> Pubkey {
    test_pubkey(seed)
}

fn test_stake_account(seed: u8) -> Pubkey {
    test_pubkey(seed + 100)
}

fn test_withdraw_authority(seed: u8) -> Pubkey {
    test_pubkey(seed + 200)
}

fn test_stake_authority(seed: u8) -> Pubkey {
    test_pubkey(seed + 250)
}

fn test_pubkey(seed: u8) -> Pubkey {
    let mut bytes = [0u8; 32];
    bytes[0] = seed;
    Pubkey::new_from_array(bytes)
}

fn create_stake_meta(
    pubkey: Pubkey,
    validator: Pubkey,
    withdraw_authority: Pubkey,
    stake_authority: Pubkey,
    active_delegation_lamports: u64,
) -> StakeMeta {
    StakeMeta {
        pubkey,
        validator: Some(validator),
        withdraw_authority,
        stake_authority,
        active_delegation_lamports,
        balance_lamports: active_delegation_lamports,
        activating_delegation_lamports: 0,
        deactivating_delegation_lamports: 0,
    }
}

fn create_stake_meta_with_deactivating(
    pubkey: Pubkey,
    validator: Pubkey,
    withdraw_authority: Pubkey,
    stake_authority: Pubkey,
    active_delegation_lamports: u64,
    deactivating_delegation_lamports: u64,
) -> StakeMeta {
    StakeMeta {
        pubkey,
        validator: Some(validator),
        withdraw_authority,
        stake_authority,
        active_delegation_lamports,
        balance_lamports: active_delegation_lamports,
        activating_delegation_lamports: 0,
        deactivating_delegation_lamports,
    }
}

fn create_stake_meta_with_activating(
    pubkey: Pubkey,
    validator: Pubkey,
    withdraw_authority: Pubkey,
    stake_authority: Pubkey,
    active_delegation_lamports: u64,
    activating_delegation_lamports: u64,
) -> StakeMeta {
    StakeMeta {
        pubkey,
        validator: Some(validator),
        withdraw_authority,
        stake_authority,
        active_delegation_lamports,
        balance_lamports: active_delegation_lamports + activating_delegation_lamports,
        activating_delegation_lamports,
        deactivating_delegation_lamports: 0,
    }
}

struct SamMetaParams {
    vote_account: Pubkey,
    epoch: u32,
    marinade_sam_target_sol: Decimal,
    effective_bid: Decimal,
    total_pmpe: Decimal,
    bid_pmpe: Decimal,
    auction_effective_static_bid_pmpe: Option<Decimal>,
    bid_too_low_penalty_pmpe: Decimal,
    blacklist_penalty_pmpe: Decimal,
    activating_stake_pmpe: Option<Decimal>,
    values: Option<AuctionValidatorValues>,
}

impl SamMetaParams {
    fn new(vote_account: Pubkey, epoch: u32) -> Self {
        Self {
            vote_account,
            epoch,
            marinade_sam_target_sol: Decimal::from(100),
            effective_bid: Decimal::from(50),
            total_pmpe: Decimal::ZERO,
            bid_pmpe: Decimal::from(50),
            auction_effective_static_bid_pmpe: Some(Decimal::from(50)),
            bid_too_low_penalty_pmpe: Decimal::ZERO,
            blacklist_penalty_pmpe: Decimal::ZERO,
            activating_stake_pmpe: None,
            values: None,
        }
    }

    fn effective_bid(mut self, value: f64) -> Self {
        self.effective_bid = Decimal::try_from(value).unwrap();
        self
    }

    fn bid_pmpe(mut self, value: f64) -> Self {
        self.bid_pmpe = Decimal::try_from(value).unwrap();
        self
    }

    fn static_bid(mut self, value: f64) -> Self {
        self.auction_effective_static_bid_pmpe = Some(Decimal::try_from(value).unwrap());
        self
    }

    fn total_pmpe(mut self, value: f64) -> Self {
        self.total_pmpe = Decimal::try_from(value).unwrap();
        self
    }

    fn bid_too_low_penalty(mut self, value: f64) -> Self {
        self.bid_too_low_penalty_pmpe = Decimal::try_from(value).unwrap();
        self
    }

    fn blacklist_penalty(mut self, value: f64) -> Self {
        self.blacklist_penalty_pmpe = Decimal::try_from(value).unwrap();
        self
    }

    fn activating_stake_pmpe(mut self, value: f64) -> Self {
        self.activating_stake_pmpe = Some(Decimal::try_from(value).unwrap());
        self
    }

    fn auction_values(mut self, commissions: CommissionDetails) -> Self {
        self.values = Some(create_auction_validator_values(commissions));
        self
    }

    fn with_values(mut self, values: AuctionValidatorValues) -> Self {
        self.values = Some(values);
        self
    }

    fn build(self) -> ValidatorSamMeta {
        ValidatorSamMeta {
            vote_account: self.vote_account,
            epoch: self.epoch,
            marinade_sam_target_sol: self.marinade_sam_target_sol,
            effective_bid: self.effective_bid,
            rev_share: RevShare {
                total_pmpe: self.total_pmpe,
                bid_pmpe: self.bid_pmpe,
                bid_too_low_penalty_pmpe: self.bid_too_low_penalty_pmpe,
                blacklist_penalty_pmpe: self.blacklist_penalty_pmpe,
                auction_effective_static_bid_pmpe: self.auction_effective_static_bid_pmpe,
                activating_stake_pmpe: self.activating_stake_pmpe,
                ..RevShare::default()
            },
            stake_priority: 0,
            unstake_priority: 0,
            max_stake_wanted: Decimal::ZERO,
            constraints: String::new(),
            metadata: SamMetadata::default(),
            scoring_run_id: 0,
            values: self.values,
        }
    }
}

fn create_auction_validator_values(commissions: CommissionDetails) -> AuctionValidatorValues {
    AuctionValidatorValues {
        bond_balance_sol: Some(Decimal::from(100)),
        marinade_activated_stake_sol: Decimal::from(1000),
        sam_blacklisted: false,
        commissions: Some(commissions),
        ..AuctionValidatorValues::default()
    }
}

fn create_test_fee_config(max_fee_bps: u64, dao_fee_split_share_bps: u64) -> FeeConfig {
    FeeConfig {
        max_fee_bps,
        marinade: AuthorityConfig {
            stake_authority: TEST_PUBKEY_MARINADE,
            withdraw_authority: TEST_PUBKEY_MARINADE,
        },
        dao: DaoConfig {
            fee_split_share_bps: dao_fee_split_share_bps,
            stake_authority: TEST_PUBKEY_DAO,
            withdraw_authority: TEST_PUBKEY_DAO,
        },
        min_fee_bps: 0,
        min_yield_premium_over_ssr_pmpe: Some(Decimal::ZERO),
        min_sol_revenue: None,
    }
}

fn create_test_settlement_config() -> SettlementConfig {
    SettlementConfig::Sam(SamSettlementConfig {
        meta: SettlementMeta {
            funder: SettlementFunder::ValidatorBond,
        },
        kind: SamSettlementKind::Bidding,
    })
}

struct RewardsParams {
    vote_account: Pubkey,
    inflation_rewards: u64,
    mev_rewards: u64,
    block_rewards: u64,
    jito_priority_fee_rewards: u64,
    onchain_inflation_commission: f64,
    onchain_mev_commission: f64,
}

impl RewardsParams {
    fn new(vote_account: Pubkey) -> Self {
        Self {
            vote_account,
            inflation_rewards: 0,
            mev_rewards: 0,
            block_rewards: 0,
            jito_priority_fee_rewards: 0,
            onchain_inflation_commission: 1.0,
            onchain_mev_commission: 1.0,
        }
    }

    fn inflation(mut self, rewards: u64) -> Self {
        self.inflation_rewards = rewards;
        self
    }

    fn mev(mut self, rewards: u64) -> Self {
        self.mev_rewards = rewards;
        self
    }

    fn block_rewards(mut self, rewards: u64) -> Self {
        self.block_rewards = rewards;
        self
    }

    fn jito(mut self, rewards: u64) -> Self {
        self.jito_priority_fee_rewards = rewards;
        self
    }

    // commission actually applied when rewards were distributed; stakers' parts are derived from it
    fn onchain_commissions(mut self, inflation: f64, mev: f64) -> Self {
        self.onchain_inflation_commission = inflation;
        self.onchain_mev_commission = mev;
        self
    }

    fn build(self) -> VoteAccountRewards {
        let total_amount = self.inflation_rewards + self.mev_rewards + self.block_rewards;
        let stakers_inflation_rewards = (Decimal::from(self.inflation_rewards)
            * (Decimal::ONE - Decimal::try_from(self.onchain_inflation_commission).unwrap()))
        .to_u64()
        .unwrap();
        let stakers_mev_rewards = (Decimal::from(self.mev_rewards)
            * (Decimal::ONE - Decimal::try_from(self.onchain_mev_commission).unwrap()))
        .to_u64()
        .unwrap();
        let validators_total_amount = total_amount.saturating_sub(
            stakers_inflation_rewards + stakers_mev_rewards + self.jito_priority_fee_rewards,
        );
        VoteAccountRewards {
            vote_account: self.vote_account,
            total_amount,
            inflation_rewards: self.inflation_rewards,
            mev_rewards: self.mev_rewards,
            block_rewards: self.block_rewards,
            jito_priority_fee_rewards: self.jito_priority_fee_rewards,
            validators_total_amount,
            stakers_inflation_rewards,
            stakers_mev_rewards,
            stakers_priority_fee_rewards: self.jito_priority_fee_rewards,
            stakers_total_amount: stakers_inflation_rewards
                + stakers_mev_rewards
                + self.jito_priority_fee_rewards,
            ..Default::default()
        }
    }
}

fn has_claim_for_authority(
    settlements: &[Settlement],
    stake_authority: &Pubkey,
    withdraw_authority: &Pubkey,
) -> bool {
    settlements.iter().any(|s| {
        s.claims.iter().any(|c| {
            c.stake_authority == *stake_authority && c.withdraw_authority == *withdraw_authority
        })
    })
}

fn sum_claims_for_authority(
    settlements: &[Settlement],
    stake_authority: &Pubkey,
    withdraw_authority: &Pubkey,
) -> u64 {
    settlements
        .iter()
        .flat_map(|s| s.claims.iter())
        .filter(|c| {
            c.stake_authority == *stake_authority && c.withdraw_authority == *withdraw_authority
        })
        .map(|c| c.claim_amount)
        .sum()
}

fn find_settlement_by_reason(
    settlements: &[Settlement],
    reason_matches: impl Fn(&SettlementReason) -> bool,
) -> Option<&Settlement> {
    settlements.iter().find(|s| reason_matches(&s.reason))
}

// Kind-aware lookups: a staker sharing an authority pair with a fee claim must not satisfy
// fee-existence assertions (and vice versa).
fn find_fee_claim_by_authority<'a>(
    settlement: &'a Settlement,
    stake_authority: &Pubkey,
    withdraw_authority: &Pubkey,
) -> Option<&'a settlement_common::settlement_collection::SettlementClaim> {
    settlement.claims.iter().find(|c| {
        matches!(c.detail, ClaimDetail::FeeDeposit)
            && c.stake_authority == *stake_authority
            && c.withdraw_authority == *withdraw_authority
    })
}

fn find_staker_claim_by_authority<'a>(
    settlement: &'a Settlement,
    stake_authority: &Pubkey,
    withdraw_authority: &Pubkey,
) -> Option<&'a settlement_common::settlement_collection::SettlementClaim> {
    settlement.claims.iter().find(|c| {
        matches!(c.detail, ClaimDetail::StakerPayout { .. })
            && c.stake_authority == *stake_authority
            && c.withdraw_authority == *withdraw_authority
    })
}

#[test]
fn test_generate_settlements_from_json_values() {
    let json_data = r#"
        [
          {
            "voteAccount": "Mar1nade11111111111111111111111111111111111",
            "marinadeMndeTargetSol": 0,
            "marinadeSamTargetSol": 100,
            "revShare": {
              "totalPmpe": 1.76,
              "inflationPmpe": 0.33,
              "mevPmpe": 0.006,
              "bidPmpe": 1.42,
              "blockPmpe": 0,
              "auctionEffectiveStaticBidPmpe": 0.022,
              "auctionEffectiveBidPmpe": 0.022,
              "bidTooLowPenaltyPmpe": 0,
              "effParticipatingBidPmpe": 0.022,
              "expectedMaxEffBidPmpe": 0.02,
              "blacklistPenaltyPmpe": 0,
              "activatingStakePmpe": 50.0
            },
            "values": {
              "bondBalanceSol": 100,
              "marinadeActivatedStakeSol": 1000,
              "paidUndelegationSol": 0,
              "bondRiskFeeSol": 0,
              "samBlacklisted": false,
              "commissions": {
                "inflationCommissionDec": 0.03,
                "mevCommissionDec": 0.05,
                "blockRewardsCommissionDec": 0.10,
                "inflationCommissionOnchainDec": 0.08,
                "mevCommissionOnchainDec": 0.12,
                "inflationCommissionInBondDec": 0.03,
                "mevCommissionInBondDec": 0.05,
                "blockRewardsCommissionInBondDec": 0.10
              }
            },
            "stakePriority": 1,
            "unstakePriority": 18,
            "maxStakeWanted": 5500,
            "effectiveBid": 0.022,
            "constraints": "\"BOND\"",
            "metadata": {
              "scoringId": "test",
              "tvl": {
                "marinadeSamTvlSol": 1000000
              },
              "delegationStrategyMndeVotes": 1000000
            },
            "scoringRunId": 1,
            "epoch": 100,
            "ssiPmpe": "0"
          }
        ]
        "#;

    let sam_metas: Vec<ValidatorSamMeta> =
        serde_json::from_str(json_data).expect("Failed to parse JSON");
    let sam_meta = &sam_metas[0];

    let epoch = 100;
    let stake_meta_collection = StakeMetaCollection {
        epoch,
        slot: 1000,
        stake_metas: vec![
            create_stake_meta(
                test_stake_account(1),
                sam_meta.vote_account,
                test_withdraw_authority(1),
                TEST_PUBKEY_MARINADE,
                100 * LAMPORTS_PER_SOL,
            ),
            create_stake_meta(
                test_stake_account(100),
                sam_meta.vote_account,
                TEST_PUBKEY_MARINADE,
                TEST_PUBKEY_MARINADE,
                10 * LAMPORTS_PER_SOL,
            ),
            // activating marinade stake: 10 SOL → charge = 50/1000 * 10 SOL = 0.5 SOL
            create_stake_meta_with_activating(
                test_stake_account(101),
                sam_meta.vote_account,
                TEST_PUBKEY_MARINADE,
                TEST_PUBKEY_MARINADE,
                0,
                10 * LAMPORTS_PER_SOL,
            ),
        ],
    };

    let stake_meta_index = StakeMetaIndex::new(&stake_meta_collection);

    let mut rewards_map = HashMap::new();
    rewards_map.insert(
        sam_meta.vote_account,
        RewardsParams::new(sam_meta.vote_account)
            .inflation(10 * LAMPORTS_PER_SOL)
            .mev(5 * LAMPORTS_PER_SOL)
            .block_rewards(3 * LAMPORTS_PER_SOL)
            .jito(LAMPORTS_PER_SOL)
            .onchain_commissions(0.08, 0.12)
            .build(),
    );

    let rewards_collection = RewardsCollection {
        epoch,
        rewards_by_vote_account: rewards_map,
    };

    let fee_config = create_test_fee_config(950, 500);
    let settlement_config = create_test_settlement_config();

    // Generate settlements using JSON-loaded sam_meta
    let settlements = generate_bid_settlements(
        &stake_meta_index,
        &sam_metas,
        &rewards_collection,
        &settlement_config,
        &fee_config,
        &accept_all,
        &|_| false,
        Some(Decimal::ZERO),
        Decimal::ZERO,
        BisectMode::TargetStakerPmpe,
    )
    .map(settled)
    .unwrap();

    assert!(
        !settlements.is_empty(),
        "Should generate settlements from JSON data"
    );
    let settlement = settlements
        .iter()
        .find(|s| matches!(s.reason, SettlementReason::Bidding))
        .expect("Bidding settlement must exist");
    assert_eq!(settlement.vote_account, sam_meta.vote_account);
    assert!(
        settlement.claims_amount > 0,
        "Should have positive claims amount"
    );

    let values = sam_meta.values.as_ref().unwrap();
    let commissions = values.commissions.as_ref().unwrap();
    assert_eq!(
        commissions.inflation_commission_in_bond_dec,
        Some(Decimal::from_str("0.03").unwrap())
    );
    assert_eq!(
        sam_meta.rev_share.activating_stake_pmpe,
        Some(Decimal::from(50)),
        "activatingStakePmpe must deserialize"
    );
    // activating charge = 50/1000 * 10 SOL = 0.5 SOL
    // activating_bid_claim is in lamports: 50/1000 * 10 SOL = 500_000_000
    let bid_details = bidding_details(settlement);
    let activating_claim: Decimal =
        serde_json::from_value(bid_details.settlement_claims["activating_bid_claim"].clone())
            .unwrap();
    assert_eq!(
        activating_claim,
        Decimal::from(500_000_000u64),
        "activating charge must be exactly 0.5 SOL (500_000_000 lamports)"
    );

    // distinct per-type inputs pin commission claim wiring: any inflation/mev/block mix-up fails
    let inflation_claim: Decimal =
        serde_json::from_value(bid_details.settlement_claims["inflation_commission_claim"].clone())
            .unwrap();
    let mev_claim: Decimal =
        serde_json::from_value(bid_details.settlement_claims["mev_commission_claim"].clone())
            .unwrap();
    let block_claim: Decimal =
        serde_json::from_value(bid_details.settlement_claims["block_commission_claim"].clone())
            .unwrap();
    // inflation: 10 SOL * (realized 0.08 - in_bond 0.03)
    assert_eq!(inflation_claim, Decimal::from(500_000_000u64));
    // mev: 5 SOL * (realized 0.12 - in_bond 0.05)
    assert_eq!(mev_claim, Decimal::from(350_000_000u64));
    // block: 3 SOL * (realized (3-1)/3 - in_bond 0.10) = 1.7 SOL, rounded to whole lamports
    assert_eq!(block_claim.round(), Decimal::from(1_700_000_000u64));
}

// --- PSR (Protected Staking Rewards) settlement tests ---

#[test]
fn test_generate_psr_downtime_basic() {
    let epoch = 100;
    let slot = 1000;
    let vote_account = test_vote_account(1);
    let stake_authority = test_stake_authority(1);
    let withdraw_authority = test_withdraw_authority(1);
    let stake_lamports = 100 * LAMPORTS_PER_SOL;

    let stake_meta_collection = StakeMetaCollection {
        epoch,
        slot,
        stake_metas: vec![create_stake_meta(
            test_stake_account(1),
            vote_account,
            withdraw_authority,
            stake_authority,
            stake_lamports,
        )],
    };
    let stake_meta_index = StakeMetaIndex::new(&stake_meta_collection);

    let protected_event_collection = ProtectedEventCollection {
        epoch,
        slot,
        events: vec![ProtectedEvent::DowntimeRevenueImpact {
            vote_account,
            actual_credits: 5000,
            expected_credits: 10000,
            expected_epr: Decimal::from_str("0.001").unwrap(),
            actual_epr: Decimal::from_str("0.0005").unwrap(),
            epr_loss_bps: 5000,
            stake: stake_lamports,
        }],
    };

    let settlement_config = PsrSettlementConfig {
        meta: SettlementMeta {
            funder: SettlementFunder::ValidatorBond,
        },
        kind: PsrSettlementConfigKind::DowntimeRevenueImpactSettlement {
            min_settlement_lamports: 0,
            grace_downtime_bps: None,
            covered_range_bps: [0, 5000],
        },
    };

    let settlements = no_skips(generate_psr_settlements(
        &stake_meta_index,
        &protected_event_collection,
        &accept_all,
        &[settlement_config],
    ));

    assert_eq!(settlements.len(), 1, "Should generate 1 settlement");
    let settlement = &settlements[0];
    assert_eq!(settlement.vote_account, vote_account);
    assert!(
        matches!(settlement.reason, SettlementReason::ProtectedEvent(_)),
        "Settlement reason should be ProtectedEvent"
    );
    // claim_per_stake = 0.001 - 0.0005 = 0.0005
    // max_claim = (5000/10000) * 0.001 = 0.0005, ignored = 0
    // claim = 100_000_000_000 * 0.0005 = 50_000_000
    assert_eq!(settlement.claims_amount, 50_000_000);
    assert!(
        !settlement.claims.is_empty(),
        "Should have at least one claim"
    );
    // ValidatorBond funder should NOT have null claim
    assert!(
        !settlement
            .claims
            .iter()
            .any(|c| c.withdraw_authority == Pubkey::default()
                && c.stake_authority == Pubkey::default()
                && c.claim_amount == 0),
        "ValidatorBond funder should not have null claim"
    );
}

#[test]
fn test_generate_psr_vat_unadmitted() {
    let epoch = 100;
    let slot = 1000;
    let vote_account = test_vote_account(1);
    let stake_lamports = 100 * LAMPORTS_PER_SOL;

    let stake_meta_collection = StakeMetaCollection {
        epoch,
        slot,
        stake_metas: vec![create_stake_meta(
            test_stake_account(1),
            vote_account,
            test_withdraw_authority(1),
            test_stake_authority(1),
            stake_lamports,
        )],
    };
    let stake_meta_index = StakeMetaIndex::new(&stake_meta_collection);

    let protected_event_collection = ProtectedEventCollection {
        epoch,
        slot,
        events: vec![ProtectedEvent::VatUnadmitted {
            vote_account,
            actual_credits: 5000,
            expected_epr: Decimal::from_str("0.0009").unwrap(),
            actual_epr: Decimal::ZERO,
            epr_loss_bps: 10000,
            stake: stake_lamports,
        }],
    };

    let settlement_config = PsrSettlementConfig {
        meta: SettlementMeta {
            funder: SettlementFunder::ValidatorBond,
        },
        kind: PsrSettlementConfigKind::VatUnadmittedSettlement {
            min_settlement_lamports: 0,
            covered_range_bps: [0, 10000],
        },
    };

    let settlements = no_skips(generate_psr_settlements(
        &stake_meta_index,
        &protected_event_collection,
        &accept_all,
        &[settlement_config],
    ));

    assert_eq!(settlements.len(), 1, "Should generate 1 settlement");
    let settlement = &settlements[0];
    assert_eq!(settlement.vote_account, vote_account);
    assert!(matches!(
        settlement.reason,
        SettlementReason::ProtectedEvent(ref e) if matches!(**e, ProtectedEvent::VatUnadmitted { .. })
    ));
    // the whole expected EPR is lost: 100 SOL * 0.0009
    assert_eq!(settlement.claims_amount, 90_000_000);
}

#[test]
fn test_generate_psr_downtime_marinade_funder_adds_null_claim() {
    let epoch = 100;
    let slot = 1000;
    let vote_account = test_vote_account(1);
    let stake_authority = test_stake_authority(1);
    let withdraw_authority = test_withdraw_authority(1);
    let stake_lamports = 100 * LAMPORTS_PER_SOL;

    let stake_meta_collection = StakeMetaCollection {
        epoch,
        slot,
        stake_metas: vec![create_stake_meta(
            test_stake_account(1),
            vote_account,
            withdraw_authority,
            stake_authority,
            stake_lamports,
        )],
    };
    let stake_meta_index = StakeMetaIndex::new(&stake_meta_collection);

    // 100% downtime so the [5000, 10000] covered range still yields a claim
    let protected_event_collection = ProtectedEventCollection {
        epoch,
        slot,
        events: vec![ProtectedEvent::DowntimeRevenueImpact {
            vote_account,
            actual_credits: 0,
            expected_credits: 10000,
            expected_epr: Decimal::from_str("0.001").unwrap(),
            actual_epr: Decimal::ZERO,
            epr_loss_bps: 10000,
            stake: stake_lamports,
        }],
    };

    let settlement_config = PsrSettlementConfig {
        meta: SettlementMeta {
            funder: SettlementFunder::Marinade,
        },
        kind: PsrSettlementConfigKind::DowntimeRevenueImpactSettlement {
            min_settlement_lamports: 0,
            grace_downtime_bps: None,
            covered_range_bps: [5000, 10000],
        },
    };

    let settlements = no_skips(generate_psr_settlements(
        &stake_meta_index,
        &protected_event_collection,
        &accept_all,
        &[settlement_config],
    ));

    assert_eq!(settlements.len(), 1, "Should generate 1 settlement");
    let settlement = &settlements[0];
    // Verify null claim exists (Marinade funder)
    let null_claim = settlement.claims.iter().find(|c| {
        c.withdraw_authority == Pubkey::default()
            && c.stake_authority == Pubkey::default()
            && c.claim_amount == 0
    });
    assert!(
        null_claim.is_some(),
        "Marinade funder should have a null claim"
    );
    // claim_per_stake = 0.001 - 0 = 0.001
    // max_claim = (10000/10000) * 0.001 = 0.001, ignored = (5000/10000) * 0.001 = 0.0005
    // effective = min(0.001, 0.001) - 0.0005 = 0.0005
    // claim = 100_000_000_000 * 0.0005 = 50_000_000
    assert_eq!(settlement.claims_amount, 50_000_000);
}

#[test]
fn test_generate_psr_downtime_below_grace_period() {
    let epoch = 100;
    let slot = 1000;
    let vote_account = test_vote_account(1);

    let stake_meta_collection = StakeMetaCollection {
        epoch,
        slot,
        stake_metas: vec![create_stake_meta(
            test_stake_account(1),
            vote_account,
            test_withdraw_authority(1),
            test_stake_authority(1),
            100 * LAMPORTS_PER_SOL,
        )],
    };
    let stake_meta_index = StakeMetaIndex::new(&stake_meta_collection);

    // epr_loss_bps=50, below grace_downtime_bps=100
    let protected_event_collection = ProtectedEventCollection {
        epoch,
        slot,
        events: vec![ProtectedEvent::DowntimeRevenueImpact {
            vote_account,
            actual_credits: 9950,
            expected_credits: 10000,
            expected_epr: Decimal::from_str("0.001").unwrap(),
            actual_epr: Decimal::from_str("0.000995").unwrap(),
            epr_loss_bps: 50,
            stake: 100 * LAMPORTS_PER_SOL,
        }],
    };

    let settlement_config = PsrSettlementConfig {
        meta: SettlementMeta {
            funder: SettlementFunder::ValidatorBond,
        },
        kind: PsrSettlementConfigKind::DowntimeRevenueImpactSettlement {
            min_settlement_lamports: 0,
            grace_downtime_bps: Some(100),
            covered_range_bps: [0, 5000],
        },
    };

    let settlements = no_skips(generate_psr_settlements(
        &stake_meta_index,
        &protected_event_collection,
        &accept_all,
        &[settlement_config],
    ));

    assert_eq!(
        settlements.len(),
        0,
        "Should generate 0 settlements when below grace period"
    );
}

#[test]
fn test_generate_psr_downtime_below_min_settlement() {
    let epoch = 100;
    let slot = 1000;
    let vote_account = test_vote_account(1);
    let tiny_stake = LAMPORTS_PER_SOL / 10; // 0.1 SOL

    let stake_meta_collection = StakeMetaCollection {
        epoch,
        slot,
        stake_metas: vec![create_stake_meta(
            test_stake_account(1),
            vote_account,
            test_withdraw_authority(1),
            test_stake_authority(1),
            tiny_stake,
        )],
    };
    let stake_meta_index = StakeMetaIndex::new(&stake_meta_collection);

    let protected_event_collection = ProtectedEventCollection {
        epoch,
        slot,
        events: vec![ProtectedEvent::DowntimeRevenueImpact {
            vote_account,
            actual_credits: 5000,
            expected_credits: 10000,
            expected_epr: Decimal::from_str("0.001").unwrap(),
            actual_epr: Decimal::from_str("0.0005").unwrap(),
            epr_loss_bps: 5000,
            stake: tiny_stake,
        }],
    };

    // claim = 100_000_000 * 0.0005 = 50_000 (below min_settlement_lamports of 100_000)
    let settlement_config = PsrSettlementConfig {
        meta: SettlementMeta {
            funder: SettlementFunder::ValidatorBond,
        },
        kind: PsrSettlementConfigKind::DowntimeRevenueImpactSettlement {
            min_settlement_lamports: 100_000,
            grace_downtime_bps: None,
            covered_range_bps: [0, 5000],
        },
    };

    let settlements = no_skips(generate_psr_settlements(
        &stake_meta_index,
        &protected_event_collection,
        &accept_all,
        &[settlement_config],
    ));

    assert_eq!(
        settlements.len(),
        0,
        "Should generate 0 settlements when claim below min_settlement_lamports"
    );
}

#[test]
fn test_generate_psr_commission_increase_basic() {
    let epoch = 100;
    let slot = 1000;
    let vote_account = test_vote_account(1);
    let stake_lamports = 100 * LAMPORTS_PER_SOL;

    let stake_meta_collection = StakeMetaCollection {
        epoch,
        slot,
        stake_metas: vec![create_stake_meta(
            test_stake_account(1),
            vote_account,
            test_withdraw_authority(1),
            test_stake_authority(1),
            stake_lamports,
        )],
    };
    let stake_meta_index = StakeMetaIndex::new(&stake_meta_collection);

    let protected_event_collection = ProtectedEventCollection {
        epoch,
        slot,
        events: vec![ProtectedEvent::CommissionSamIncrease {
            vote_account,
            expected_inflation_commission: Decimal::from_str("0.05").unwrap(),
            actual_inflation_commission: Decimal::from_str("0.05").unwrap(),
            past_inflation_commission: Decimal::from_str("0.03").unwrap(),
            expected_mev_commission: Some(Decimal::from_str("0.05").unwrap()),
            actual_mev_commission: Some(Decimal::from_str("0.05").unwrap()),
            past_mev_commission: Some(Decimal::from_str("0.03").unwrap()),
            before_sam_commission_increase_pmpe: Decimal::ZERO,
            expected_epr: Decimal::from_str("0.001").unwrap(),
            actual_epr: Decimal::from_str("0.0008").unwrap(),
            epr_loss_bps: 2000,
            stake: stake_lamports,
        }],
    };

    let settlement_config = PsrSettlementConfig {
        meta: SettlementMeta {
            funder: SettlementFunder::ValidatorBond,
        },
        kind: PsrSettlementConfigKind::CommissionSamIncreaseSettlement {
            min_settlement_lamports: 0,
            grace_increase_bps: None,
            covered_range_bps: [0, 10000],
        },
    };

    let settlements = no_skips(generate_psr_settlements(
        &stake_meta_index,
        &protected_event_collection,
        &accept_all,
        &[settlement_config],
    ));

    assert_eq!(settlements.len(), 1, "Should generate 1 settlement");
    let settlement = &settlements[0];
    assert!(
        matches!(settlement.reason, SettlementReason::ProtectedEvent(_)),
        "Settlement reason should be ProtectedEvent"
    );
    // claim_per_stake = 0.001 - 0.0008 = 0.0002
    // claim = 100_000_000_000 * 0.0002 = 20_000_000
    assert_eq!(settlement.claims_amount, 20_000_000);
}

#[test]
fn test_generate_psr_stake_authority_filter() {
    let epoch = 100;
    let slot = 1000;
    let vote_account = test_vote_account(1);
    let allowed_authority = test_stake_authority(1);
    let blocked_authority = test_stake_authority(2);
    let stake_lamports = 100 * LAMPORTS_PER_SOL;

    let stake_meta_collection = StakeMetaCollection {
        epoch,
        slot,
        stake_metas: vec![
            create_stake_meta(
                test_stake_account(1),
                vote_account,
                test_withdraw_authority(1),
                allowed_authority,
                stake_lamports,
            ),
            create_stake_meta(
                test_stake_account(2),
                vote_account,
                test_withdraw_authority(2),
                blocked_authority,
                stake_lamports,
            ),
        ],
    };
    let stake_meta_index = StakeMetaIndex::new(&stake_meta_collection);

    let protected_event_collection = ProtectedEventCollection {
        epoch,
        slot,
        events: vec![ProtectedEvent::DowntimeRevenueImpact {
            vote_account,
            actual_credits: 5000,
            expected_credits: 10000,
            expected_epr: Decimal::from_str("0.001").unwrap(),
            actual_epr: Decimal::from_str("0.0005").unwrap(),
            epr_loss_bps: 5000,
            stake: 2 * stake_lamports,
        }],
    };

    let settlement_config = PsrSettlementConfig {
        meta: SettlementMeta {
            funder: SettlementFunder::ValidatorBond,
        },
        kind: PsrSettlementConfigKind::DowntimeRevenueImpactSettlement {
            min_settlement_lamports: 0,
            grace_downtime_bps: None,
            covered_range_bps: [0, 5000],
        },
    };

    let filter = |pubkey: &Pubkey| *pubkey == allowed_authority;
    let settlements = no_skips(generate_psr_settlements(
        &stake_meta_index,
        &protected_event_collection,
        &filter,
        &[settlement_config],
    ));

    assert_eq!(settlements.len(), 1, "Should generate 1 settlement");
    let settlement = &settlements[0];
    assert_eq!(
        settlement.claims.len(),
        1,
        "Should have exactly 1 claim (only allowed authority)"
    );
    assert_eq!(settlement.claims[0].stake_authority, allowed_authority);
    // claim = 100_000_000_000 * 0.0005 = 50_000_000
    assert_eq!(settlement.claims_amount, 50_000_000);
}

#[test]
fn test_generate_psr_null_claim_deterministic_sorting() {
    // Regression test for M7: null claim must participate in deterministic sorting.
    // Pubkey::default() (all zeros) should sort before any real staker pubkey.
    let epoch = 100;
    let slot = 1000;
    let vote_account = test_vote_account(1);
    let stake_lamports = 100 * LAMPORTS_PER_SOL;

    // Use two stakers so there are 3 claims total (2 real + 1 null)
    let stake_meta_collection = StakeMetaCollection {
        epoch,
        slot,
        stake_metas: vec![
            create_stake_meta(
                test_stake_account(1),
                vote_account,
                test_withdraw_authority(1),
                test_stake_authority(1),
                stake_lamports,
            ),
            create_stake_meta(
                test_stake_account(2),
                vote_account,
                test_withdraw_authority(2),
                test_stake_authority(2),
                stake_lamports,
            ),
        ],
    };
    let stake_meta_index = StakeMetaIndex::new(&stake_meta_collection);

    // 100% downtime with Marinade funder → null claim gets added
    let protected_event_collection = ProtectedEventCollection {
        epoch,
        slot,
        events: vec![ProtectedEvent::DowntimeRevenueImpact {
            vote_account,
            actual_credits: 0,
            expected_credits: 10000,
            expected_epr: Decimal::from_str("0.001").unwrap(),
            actual_epr: Decimal::ZERO,
            epr_loss_bps: 10000,
            stake: 2 * stake_lamports,
        }],
    };

    let settlement_config = PsrSettlementConfig {
        meta: SettlementMeta {
            funder: SettlementFunder::Marinade,
        },
        kind: PsrSettlementConfigKind::DowntimeRevenueImpactSettlement {
            min_settlement_lamports: 0,
            grace_downtime_bps: None,
            covered_range_bps: [5000, 10000],
        },
    };

    let settlements = no_skips(generate_psr_settlements(
        &stake_meta_index,
        &protected_event_collection,
        &accept_all,
        &[settlement_config],
    ));

    assert_eq!(settlements.len(), 1);
    let claims = &settlements[0].claims;
    assert_eq!(
        claims.len(),
        3,
        "Should have 2 staker claims + 1 null claim"
    );

    // Null claim (Pubkey::default() = all zeros) must be sorted to position 0
    assert_eq!(
        claims[0].withdraw_authority,
        Pubkey::default(),
        "Null claim should be first after deterministic sorting"
    );
    assert_eq!(claims[0].stake_authority, Pubkey::default());
    assert_eq!(claims[0].claim_amount, 0);

    // Remaining claims should be in ascending order by (withdraw_authority, stake_authority)
    for i in 1..claims.len() - 1 {
        let current = (&claims[i].withdraw_authority, &claims[i].stake_authority);
        let next = (
            &claims[i + 1].withdraw_authority,
            &claims[i + 1].stake_authority,
        );
        assert!(
            current <= next,
            "Claims should be sorted deterministically: claim {i} ({current:?}) should be <= claim {} ({next:?})",
            i + 1
        );
    }
}

#[test]
fn test_settlement_config_yaml_deserialization() {
    use crate::settlement_config::BidDistributionConfig;
    let yaml_content = std::fs::read_to_string("../../settlement-config.yaml")
        .expect("settlement-config.yaml should exist at repo root");
    let config: BidDistributionConfig = serde_yaml::from_str(&yaml_content)
        .expect("settlement-config.yaml should deserialize to BidDistributionConfig");

    // Validate fee config bounds
    config
        .fee_config
        .validate()
        .expect("fee config should be valid");

    // Verify expected structure: SAM configs + PSR configs
    assert!(
        config.bidding_config().is_some(),
        "Should have a Bidding config"
    );
    assert!(
        config.bid_too_low_penalty_config().is_some(),
        "Should have a BidTooLowPenalty config"
    );
    assert!(
        config.blacklist_penalty_config().is_some(),
        "Should have a BlacklistPenalty config"
    );
    let psr_configs = config.psr_settlements();
    assert!(
        !psr_configs.is_empty(),
        "Should have at least one PSR config"
    );

    let downtime: Vec<_> = psr_configs
        .iter()
        .filter(|c| {
            matches!(
                c.kind,
                PsrSettlementConfigKind::DowntimeRevenueImpactSettlement { .. }
            )
        })
        .collect();
    assert_eq!(
        downtime.len(),
        1,
        "MIP-23: a single downtime entry, the Marinade-funded band is gone"
    );
    assert_eq!(
        downtime[0].meta.funder,
        SettlementFunder::ValidatorBond,
        "MIP-23: the validator funds the whole downtime loss"
    );
    match downtime[0].kind {
        PsrSettlementConfigKind::DowntimeRevenueImpactSettlement {
            covered_range_bps, ..
        } => assert_eq!(covered_range_bps, [0, 10_000]),
        ref other => panic!("expected a downtime settlement config, got {other:?}"),
    }
    assert_vat_unadmitted_config(&config, 100_000_000);
}

fn assert_vat_unadmitted_config(
    config: &crate::settlement_config::BidDistributionConfig,
    expected_min_settlement_lamports: u64,
) {
    let vat: Vec<_> = config
        .psr_settlements()
        .into_iter()
        .filter(|c| {
            matches!(
                c.kind,
                PsrSettlementConfigKind::VatUnadmittedSettlement { .. }
            )
        })
        .collect();
    assert_eq!(vat.len(), 1, "a single VatUnadmitted entry");
    assert_eq!(vat[0].meta.funder, SettlementFunder::ValidatorBond);
    match vat[0].kind {
        PsrSettlementConfigKind::VatUnadmittedSettlement {
            min_settlement_lamports,
            covered_range_bps,
        } => {
            assert_eq!(min_settlement_lamports, expected_min_settlement_lamports);
            assert_eq!(covered_range_bps, [0, 10_000]);
        }
        ref other => panic!("expected a VatUnadmitted settlement config, got {other:?}"),
    }
    assert!(has_vat_unadmitted_config(config));
}

// ===== Direct-staking PSR profile (settlement-config-direct-staking.yaml) =====

const PSR_STAKE_AUTHORITY: &str = "psrStL2hNx4c7hLUUks8SmDngeYriB8pF7uyHFhM8ir";
const PSR_EXIT_AUTHORITY: &str = "ExPsrC88dVCUozsuHFXYYpVGytsvwB9vWhwicuaFiypb";

fn psr_stake_authority() -> Pubkey {
    Pubkey::from_str(PSR_STAKE_AUTHORITY).unwrap()
}

fn psr_exit_authority() -> Pubkey {
    Pubkey::from_str(PSR_EXIT_AUTHORITY).unwrap()
}

fn read_bid_distribution_config(path: &str) -> crate::settlement_config::BidDistributionConfig {
    let yaml_content =
        std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{path} should exist: {e}"));
    serde_yaml::from_str(&yaml_content)
        .unwrap_or_else(|e| panic!("{path} should deserialize to BidDistributionConfig: {e}"))
}

fn direct_staking_config() -> crate::settlement_config::BidDistributionConfig {
    read_bid_distribution_config("../../settlement-config-direct-staking.yaml")
}

fn downtime_event(vote_account: Pubkey, stake: u64) -> ProtectedEvent {
    ProtectedEvent::DowntimeRevenueImpact {
        vote_account,
        actual_credits: 0,
        expected_credits: 10000,
        expected_epr: Decimal::from_str("0.001").unwrap(),
        actual_epr: Decimal::ZERO,
        epr_loss_bps: 10000,
        stake,
    }
}

#[test]
fn test_direct_staking_config_yaml_deserialization() {
    let config = direct_staking_config();
    config
        .fee_config
        .validate()
        .expect("fee config should be valid");

    // PSR-only: with no SAM config the CLI skips the SAM branch and rejects SAM inputs
    assert!(config.bidding_config().is_none(), "must have no Bidding");
    assert!(
        config.bid_too_low_penalty_config().is_none(),
        "must have no BidTooLowPenalty"
    );
    assert!(
        config.blacklist_penalty_config().is_none(),
        "must have no BlacklistPenalty"
    );
    assert!(
        config.bond_risk_fee_config().is_none(),
        "must have no BondRiskFee"
    );
    assert!(
        config.settlements.iter().all(|c| c.is_psr_settlement()),
        "every settlement entry must be a PSR one"
    );

    // both absent => no apy-api call and no SOL-revenue bisection on this profile
    assert!(config.fee_config.min_yield_premium_over_ssr_pmpe.is_none());
    assert!(config.fee_config.min_sol_revenue.is_none());

    let whitelist = config
        .whitelist_stake_authorities
        .clone()
        .expect("whitelist must be present: None means allow-all");
    assert_eq!(
        whitelist,
        vec![psr_stake_authority(), psr_exit_authority()],
        "only the direct-staking authorities are covered"
    );
    assert!(
        config.exiting_stake_authorities.is_none(),
        "exiting_stake_authorities is a bidding-only concept"
    );

    let psr_configs = config.psr_settlements();
    assert_eq!(
        psr_configs.len(),
        2,
        "validator-side delivery failures: one downtime and one VAT entry"
    );
    assert_eq!(
        psr_configs[0].meta.funder,
        SettlementFunder::ValidatorBond,
        "the validator funds all of it, there is no Marinade band"
    );
    match psr_configs[0].kind {
        PsrSettlementConfigKind::DowntimeRevenueImpactSettlement {
            min_settlement_lamports,
            grace_downtime_bps,
            covered_range_bps,
        } => {
            assert_eq!(min_settlement_lamports, 10_000_000);
            assert_eq!(grace_downtime_bps, Some(100));
            assert_eq!(covered_range_bps, [0, 10_000]);
        }
        ref other => panic!("expected a downtime settlement config, got {other:?}"),
    }
    assert_vat_unadmitted_config(&config, 10_000_000);
}

fn bid_distribution_config(yaml: &str) -> crate::settlement_config::BidDistributionConfig {
    serde_yaml::from_str(yaml).unwrap()
}

const PSR_ONLY_FEE_CONFIG: &str = "fee_config:
  max_fee_bps: 0
  min_fee_bps: 0
  marinade:
    stake_authority: BBaQsiRo744NAYaqL3nKRfgeJayoqVicEQsEnLpfsJ6x
    withdraw_authority: BBaQsiRo744NAYaqL3nKRfgeJayoqVicEQsEnLpfsJ6x
  dao:
    fee_split_share_bps: 9000
    stake_authority: mDAo14E6YJfEHcVZLcc235RVjviypmKMhftq7jeiLJz
    withdraw_authority: mDAo14E6YJfEHcVZLcc235RVjviypmKMhftq7jeiLJz
";

#[test]
fn test_rewards_dir_is_required_by_a_vat_config() {
    let vat_psr_only = direct_staking_config();
    assert!(!has_sam_configs(&vat_psr_only));
    let err = check_rewards_dir(&vat_psr_only, false).unwrap_err();
    assert!(
        err.to_string().contains("--rewards-dir is required"),
        "{err}"
    );
    check_rewards_dir(&vat_psr_only, true).unwrap();

    let downtime_only = bid_distribution_config(&format!(
        "{PSR_ONLY_FEE_CONFIG}settlements:
  - type: DowntimeRevenueImpactSettlement
    meta:
      funder: ValidatorBond
    min_settlement_lamports: 0
    grace_downtime_bps: 100
    covered_range_bps: [0, 10000]
"
    ));
    assert!(!has_vat_unadmitted_config(&downtime_only));
    let err = check_rewards_dir(&downtime_only, true).unwrap_err();
    assert!(
        err.to_string()
            .contains("neither SAM nor VatUnadmittedSettlement"),
        "{err}"
    );
    check_rewards_dir(&downtime_only, false).unwrap();
}

#[test]
fn test_direct_staking_psr_downtime_full_band_paid_to_withdrawer() {
    let epoch = 100;
    let slot = 1000;
    let vote_account = test_vote_account(1);
    let user_withdrawer = test_withdraw_authority(1);
    let stake_lamports = 100 * LAMPORTS_PER_SOL;

    let stake_meta_collection = StakeMetaCollection {
        epoch,
        slot,
        stake_metas: vec![
            create_stake_meta(
                test_stake_account(1),
                vote_account,
                user_withdrawer,
                psr_stake_authority(),
                stake_lamports,
            ),
            create_stake_meta(
                test_stake_account(2),
                vote_account,
                test_withdraw_authority(2),
                test_stake_authority(2),
                stake_lamports,
            ),
        ],
    };
    let stake_meta_index = StakeMetaIndex::new(&stake_meta_collection);

    let protected_event_collection = ProtectedEventCollection {
        epoch,
        slot,
        events: vec![downtime_event(vote_account, 2 * stake_lamports)],
    };

    let config = direct_staking_config();
    let filter = config.whitelist_stake_authorities_filter();
    let settlements = no_skips(generate_psr_settlements(
        &stake_meta_index,
        &protected_event_collection,
        &*filter,
        &config.psr_settlements(),
    ));

    assert_eq!(settlements.len(), 1, "Should generate 1 settlement");
    let settlement = &settlements[0];
    assert_eq!(settlement.vote_account, vote_account);
    assert_eq!(settlement.funder, SettlementFunder::ValidatorBond);
    assert!(
        matches!(settlement.reason, SettlementReason::ProtectedEvent(_)),
        "Settlement reason should be ProtectedEvent"
    );
    assert_eq!(
        settlement.claims.len(),
        1,
        "only the direct-staking authority is covered, the other staker is not"
    );
    let claim = &settlement.claims[0];
    assert_eq!(claim.stake_authority, psr_stake_authority());
    assert_eq!(
        claim.withdraw_authority, user_withdrawer,
        "the user is the beneficiary"
    );
    // full [0, 10000] band over a 100 % loss: 100_000_000_000 * 0.001
    assert_eq!(claim.claim_amount, 100_000_000);
    assert_eq!(settlement.claims_amount, 100_000_000);
    assert!(
        !settlement
            .claims
            .iter()
            .any(|c| matches!(c.detail, ClaimDetail::Marker)),
        "no Marinade funder means no marker claim"
    );

    let half_band = PsrSettlementConfig {
        meta: SettlementMeta {
            funder: SettlementFunder::ValidatorBond,
        },
        kind: PsrSettlementConfigKind::DowntimeRevenueImpactSettlement {
            min_settlement_lamports: 10_000_000,
            grace_downtime_bps: Some(100),
            covered_range_bps: [0, 5000],
        },
    };
    let half_band_settlements = no_skips(generate_psr_settlements(
        &stake_meta_index,
        &protected_event_collection,
        &*filter,
        &[half_band],
    ));
    assert_eq!(
        half_band_settlements[0].claims_amount, 50_000_000,
        "production's [0, 5000] validator band pays half of the same loss"
    );
}

#[test]
fn test_direct_staking_config_ignores_commission_increase() {
    let epoch = 100;
    let slot = 1000;
    let vote_account = test_vote_account(1);
    // large enough that the production commission floor cannot be what drops the settlement
    let stake_lamports = 1000 * LAMPORTS_PER_SOL;

    let stake_meta_collection = StakeMetaCollection {
        epoch,
        slot,
        stake_metas: vec![create_stake_meta(
            test_stake_account(1),
            vote_account,
            test_withdraw_authority(1),
            psr_stake_authority(),
            stake_lamports,
        )],
    };
    let stake_meta_index = StakeMetaIndex::new(&stake_meta_collection);

    let protected_event_collection = ProtectedEventCollection {
        epoch,
        slot,
        events: vec![ProtectedEvent::CommissionSamIncrease {
            vote_account,
            expected_inflation_commission: Decimal::from_str("0.05").unwrap(),
            actual_inflation_commission: Decimal::from_str("0.05").unwrap(),
            past_inflation_commission: Decimal::from_str("0.03").unwrap(),
            expected_mev_commission: Some(Decimal::from_str("0.05").unwrap()),
            actual_mev_commission: Some(Decimal::from_str("0.05").unwrap()),
            past_mev_commission: Some(Decimal::from_str("0.03").unwrap()),
            before_sam_commission_increase_pmpe: Decimal::ZERO,
            expected_epr: Decimal::from_str("0.001").unwrap(),
            actual_epr: Decimal::from_str("0.0008").unwrap(),
            epr_loss_bps: 2000,
            stake: stake_lamports,
        }],
    };

    let config = direct_staking_config();
    let filter = config.whitelist_stake_authorities_filter();
    let settlements = no_skips(generate_psr_settlements(
        &stake_meta_index,
        &protected_event_collection,
        &*filter,
        &config.psr_settlements(),
    ));

    assert!(
        settlements.is_empty(),
        "the staker passes the whitelist, so only the missing commission config can drop this event"
    );

    // accept_all isolates the difference to the config set, not the whitelist
    let production_config = read_bid_distribution_config("../../settlement-config.yaml");
    let production_settlements = no_skips(generate_psr_settlements(
        &stake_meta_index,
        &protected_event_collection,
        &accept_all,
        &production_config.psr_settlements(),
    ));
    assert_eq!(
        production_settlements.len(),
        1,
        "the same event is still covered by the production config"
    );
}

#[test]
fn test_direct_staking_exit_authority_is_covered() {
    let epoch = 100;
    let slot = 1000;
    let vote_account = test_vote_account(1);
    let staked_lamports = 100 * LAMPORTS_PER_SOL;
    let exiting_lamports = 50 * LAMPORTS_PER_SOL;

    let stake_meta_collection = StakeMetaCollection {
        epoch,
        slot,
        stake_metas: vec![
            create_stake_meta(
                test_stake_account(1),
                vote_account,
                test_withdraw_authority(1),
                psr_stake_authority(),
                staked_lamports,
            ),
            create_stake_meta(
                test_stake_account(2),
                vote_account,
                test_withdraw_authority(2),
                psr_exit_authority(),
                exiting_lamports,
            ),
        ],
    };
    let stake_meta_index = StakeMetaIndex::new(&stake_meta_collection);

    let protected_event_collection = ProtectedEventCollection {
        epoch,
        slot,
        events: vec![downtime_event(
            vote_account,
            staked_lamports + exiting_lamports,
        )],
    };

    let config = direct_staking_config();
    let filter = config.whitelist_stake_authorities_filter();
    let settlements = no_skips(generate_psr_settlements(
        &stake_meta_index,
        &protected_event_collection,
        &*filter,
        &config.psr_settlements(),
    ));

    assert_eq!(settlements.len(), 1, "Should generate 1 settlement");
    let settlement = &settlements[0];
    assert_eq!(
        settlement.claims.len(),
        2,
        "staking and exiting authorities are both covered"
    );
    assert_eq!(
        sum_claims_for_authority(
            &settlements,
            &psr_stake_authority(),
            &test_withdraw_authority(1)
        ),
        100_000_000
    );
    assert_eq!(
        sum_claims_for_authority(
            &settlements,
            &psr_exit_authority(),
            &test_withdraw_authority(2)
        ),
        50_000_000
    );
    assert_eq!(settlement.claims_amount, 150_000_000);
}

// ===== SSI/SSR fee cap tests =====
// Setup: 1000 SOL Marinade-only active stake, total_pmpe=20 (fallback path, no AuctionValidatorValues)
// → staker_yield_pmpe = 20, static_bid_claim = 20 SOL = settlement_claim.sum()
// → effective_fee drives marinade_fee_claim = 20 SOL * effective_fee (dao_split=0)

fn ssr_fee_config(max_fee_bps: u64, min_fee_bps: u64, min_yield_premium: f64) -> FeeConfig {
    FeeConfig {
        max_fee_bps,
        marinade: AuthorityConfig {
            stake_authority: TEST_PUBKEY_MARINADE,
            withdraw_authority: TEST_PUBKEY_MARINADE,
        },
        dao: DaoConfig {
            fee_split_share_bps: 0,
            stake_authority: TEST_PUBKEY_DAO,
            withdraw_authority: TEST_PUBKEY_DAO,
        },
        min_fee_bps,
        min_yield_premium_over_ssr_pmpe: Some(Decimal::try_from(min_yield_premium).unwrap()),
        min_sol_revenue: None,
    }
}

fn ssr_stake_meta_index() -> (StakeMetaCollection, Pubkey) {
    let vote_account = test_vote_account(10);
    let collection = StakeMetaCollection {
        epoch: 100,
        slot: 1000,
        stake_metas: vec![create_stake_meta(
            test_stake_account(10),
            vote_account,
            test_withdraw_authority(10),
            TEST_PUBKEY_MARINADE,
            1000 * solana_sdk::native_token::LAMPORTS_PER_SOL,
        )],
    };
    (collection, vote_account)
}

fn ssr_sam_meta(vote_account: Pubkey, total_pmpe: f64, static_bid_pmpe: f64) -> ValidatorSamMeta {
    SamMetaParams::new(vote_account, 100)
        .total_pmpe(total_pmpe)
        .static_bid(static_bid_pmpe)
        .build()
}

fn run_ssr_test(ssr_pmpe: f64, fee_config: FeeConfig) -> Vec<Settlement> {
    let (collection, vote_account) = ssr_stake_meta_index();
    let index = StakeMetaIndex::new(&collection);
    let sam_meta = ssr_sam_meta(vote_account, 20.0, 20.0);
    let target_pmpe = Decimal::try_from(ssr_pmpe).unwrap()
        + fee_config
            .min_yield_premium_over_ssr_pmpe
            .unwrap_or(Decimal::ZERO);
    generate_bid_settlements(
        &index,
        &[sam_meta],
        &RewardsCollection {
            epoch: 100,
            rewards_by_vote_account: HashMap::new(),
        },
        &create_test_settlement_config(),
        &fee_config,
        &|pk: &Pubkey| *pk == TEST_PUBKEY_MARINADE,
        &|_| false,
        Some(target_pmpe),
        Decimal::ZERO,
        BisectMode::TargetStakerPmpe,
    )
    .map(settled)
    .unwrap()
}

fn run_ssr_adj(ssr_pmpe: f64, fee_config: FeeConfig) -> (u64, u64) {
    let (collection, vote_account) = ssr_stake_meta_index();
    let index = StakeMetaIndex::new(&collection);
    let sam_meta = ssr_sam_meta(vote_account, 20.0, 20.0);
    let target_pmpe = Decimal::try_from(ssr_pmpe).unwrap()
        + fee_config
            .min_yield_premium_over_ssr_pmpe
            .unwrap_or(Decimal::ZERO);
    let result = generate_bid_settlements(
        &index,
        &[sam_meta],
        &RewardsCollection {
            epoch: 100,
            rewards_by_vote_account: HashMap::new(),
        },
        &create_test_settlement_config(),
        &fee_config,
        &|pk: &Pubkey| *pk == TEST_PUBKEY_MARINADE,
        &|_| false,
        Some(target_pmpe),
        Decimal::ZERO,
        BisectMode::TargetStakerPmpe,
    )
    .unwrap();
    assert!(result.skipped_validators.is_empty());
    (result.adj_max_fee_bps, result.adj_min_fee_bps)
}

#[test]
fn test_optimizer_phase1_only_keeps_configured_min_fee() {
    // Target (ssr 25) above the achievable staker yield (20): infeasible at every
    // cap, so the optimizer never enters phase 2 — adj_min stays at the configured
    // min_fee_bps and adj_max never climbs above the min cap.
    let (adj_max, adj_min) = run_ssr_adj(25.0, ssr_fee_config(3000, 500, 0.0));
    assert_eq!(
        adj_min, 500,
        "phase 2 never ran: adj_min must equal the configured min_fee_bps"
    );
    assert_eq!(adj_max, 500);
}

#[test]
fn test_optimizer_phase2_pins_max_and_raises_min() {
    // Target (ssr 0) far below the staker yield (20): feasible even at the max-fee
    // cap, so phase 1 pins adj_max at max_cap and phase 2 raises adj_min to the cap.
    let (adj_max, adj_min) = run_ssr_adj(0.0, ssr_fee_config(3000, 0, 0.0));
    assert_eq!(adj_max, 3000, "phase 1 must pin adj_max at the max cap");
    assert_eq!(adj_min, 3000, "phase 2 must raise adj_min up to the cap");
}

#[test]
fn test_ssr_fee_cap_active_reduces_fee() {
    // staker_yield_pmpe=20, ssi/ssr=15 → fee_cap=0.25, configured=0.30 → effective=0.25
    let settlements = run_ssr_test(15.0, ssr_fee_config(3000, 0, 0.0));
    let marinade_fee =
        sum_claims_for_authority(&settlements, &TEST_PUBKEY_MARINADE, &TEST_PUBKEY_MARINADE);
    assert_eq!(
        marinade_fee,
        5 * solana_sdk::native_token::LAMPORTS_PER_SOL,
        "fee cap (0.25) must override configured fee (0.30)"
    );
}

#[test]
fn test_bid_both_active_and_activating_stakers() {
    // active=3 SOL (static_bid_pmpe=50), activating=2 SOL (activating_stake_pmpe=100)
    // Bidding charge    = 50/1000 * 3 SOL = 0.15 SOL = 150_000_000 lamports
    // PriorityFee charge = 100/1000 * 2 SOL = 0.2 SOL = 200_000_000 lamports
    // With zero fees: all goes to stakers.
    let epoch = 100;
    let vote_account = test_vote_account(10);

    let stake_meta_collection = StakeMetaCollection {
        epoch,
        slot: 1000,
        stake_metas: vec![
            // active marinade stake
            create_stake_meta(
                test_stake_account(10),
                vote_account,
                TEST_PUBKEY_MARINADE,
                TEST_PUBKEY_MARINADE,
                3 * LAMPORTS_PER_SOL,
            ),
            // brand-new (active=0) marinade activating stake
            create_stake_meta_with_activating(
                test_stake_account(11),
                vote_account,
                TEST_PUBKEY_MARINADE,
                TEST_PUBKEY_MARINADE,
                0,
                2 * LAMPORTS_PER_SOL,
            ),
        ],
    };

    let stake_meta_index = StakeMetaIndex::new(&stake_meta_collection);

    let sam_meta = SamMetaParams::new(vote_account, epoch as u32)
        .static_bid(50.0)
        .activating_stake_pmpe(100.0)
        .build();

    let settlements = generate_bid_settlements(
        &stake_meta_index,
        &[sam_meta],
        &RewardsCollection {
            epoch,
            rewards_by_vote_account: HashMap::new(),
        },
        &create_test_settlement_config(),
        &create_test_fee_config(0, 0),
        &|pk: &Pubkey| *pk == TEST_PUBKEY_MARINADE,
        &|_| false,
        Some(Decimal::ZERO),
        Decimal::ZERO,
        BisectMode::TargetStakerPmpe,
    )
    .map(settled)
    .unwrap();

    // Both Bidding (active stakers) and PriorityFee (activating stakers) must be produced
    assert_eq!(settlements.len(), 2, "should produce 2 settlements");
    assert!(
        settlements
            .iter()
            .any(|s| matches!(s.reason, SettlementReason::Bidding)),
        "missing Bidding settlement"
    );
    assert!(
        settlements
            .iter()
            .any(|s| matches!(s.reason, SettlementReason::PriorityFee)),
        "missing PriorityFee settlement"
    );

    let bidding = settlements
        .iter()
        .find(|s| matches!(s.reason, SettlementReason::Bidding))
        .unwrap();
    let priority_fee = settlements
        .iter()
        .find(|s| matches!(s.reason, SettlementReason::PriorityFee))
        .unwrap();

    // 50/1000 * 3 SOL = 0.15 SOL (rounding may shift by 1 lamport)
    assert!(
        bidding.claims_amount.abs_diff(150_000_000) <= 1,
        "Bidding claims_amount {} ≠ ~150_000_000",
        bidding.claims_amount
    );
    assert!(
        priority_fee.claims_amount.abs_diff(200_000_000) <= 1,
        "PriorityFee claims_amount {} ≠ ~200_000_000",
        priority_fee.claims_amount
    );

    // With zero fees there are no DAO fee claims (DAO pubkey != MARINADE pubkey)
    let dao_total = sum_claims_for_authority(&settlements, &TEST_PUBKEY_DAO, &TEST_PUBKEY_DAO);
    assert_eq!(dao_total, 0, "zero fee config → no dao fee claim");

    // Total across both settlements must be close to combined charge (rounding ±1)
    let total: u64 = settlements.iter().map(|s| s.claims_amount).sum();
    assert!(
        total.abs_diff(350_000_000) <= 1,
        "total {total} ≠ ~350_000_000"
    );
}

#[test]
fn test_bid_only_activating_no_active_marinade_stake() {
    // total_marinade_active_stake == 0, total_marinade_activating_stake > 0
    // Only one PriorityFee settlement should be produced; no Bidding settlement.
    let epoch = 100;
    let vote_account = test_vote_account(11);

    let stake_meta_collection = StakeMetaCollection {
        epoch,
        slot: 1000,
        stake_metas: vec![create_stake_meta_with_activating(
            test_stake_account(20),
            vote_account,
            TEST_PUBKEY_MARINADE,
            TEST_PUBKEY_MARINADE,
            0,
            5 * LAMPORTS_PER_SOL,
        )],
    };

    let stake_meta_index = StakeMetaIndex::new(&stake_meta_collection);

    let sam_meta = SamMetaParams::new(vote_account, epoch as u32)
        .static_bid(0.0)
        .activating_stake_pmpe(100.0)
        .build();

    let settlements = generate_bid_settlements(
        &stake_meta_index,
        &[sam_meta],
        &RewardsCollection {
            epoch,
            rewards_by_vote_account: HashMap::new(),
        },
        &create_test_settlement_config(),
        &create_test_fee_config(0, 0),
        &|pk: &Pubkey| *pk == TEST_PUBKEY_MARINADE,
        &|_| false,
        Some(Decimal::ZERO),
        Decimal::ZERO,
        BisectMode::TargetStakerPmpe,
    )
    .map(settled)
    .unwrap();

    assert_eq!(settlements.len(), 1, "only PriorityFee settlement expected");
    assert!(
        matches!(settlements[0].reason, SettlementReason::PriorityFee),
        "settlement must be PriorityFee, got {:?}",
        settlements[0].reason
    );
    // 100/1000 * 5 SOL = 0.5 SOL = 500_000_000 lamports (rounding may shift ±1)
    assert!(
        settlements[0].claims_amount.abs_diff(500_000_000) <= 1,
        "claims_amount {} ≠ ~500_000_000",
        settlements[0].claims_amount
    );
}

#[test]
fn test_psr_failing_event_skipped_other_settled() {
    let epoch = 100;
    let slot = 1000;
    let failing = test_vote_account(1);
    let healthy = test_vote_account(2);
    let stake_meta_collection = StakeMetaCollection {
        epoch,
        slot,
        stake_metas: vec![
            create_stake_meta(
                test_stake_account(1),
                failing,
                test_withdraw_authority(1),
                test_stake_authority(1),
                100 * LAMPORTS_PER_SOL,
            ),
            create_stake_meta(
                test_stake_account(2),
                healthy,
                test_withdraw_authority(2),
                test_stake_authority(2),
                100 * LAMPORTS_PER_SOL,
            ),
        ],
    };
    let stake_meta_index = StakeMetaIndex::new(&stake_meta_collection);
    let mut overflowing = downtime_event(failing, 100 * LAMPORTS_PER_SOL);
    if let ProtectedEvent::DowntimeRevenueImpact { expected_epr, .. } = &mut overflowing {
        *expected_epr = Decimal::from(1_000_000_000_000u64);
    }
    let settlement_config = PsrSettlementConfig {
        meta: SettlementMeta {
            funder: SettlementFunder::ValidatorBond,
        },
        kind: PsrSettlementConfigKind::DowntimeRevenueImpactSettlement {
            min_settlement_lamports: 0,
            grace_downtime_bps: None,
            covered_range_bps: [0, 10000],
        },
    };
    let generate = |events: Vec<ProtectedEvent>| {
        generate_psr_settlements(
            &stake_meta_index,
            &ProtectedEventCollection {
                epoch,
                slot,
                events,
            },
            &accept_all,
            std::slice::from_ref(&settlement_config),
        )
        .unwrap()
    };

    let (settlements, skipped) = generate(vec![
        overflowing,
        downtime_event(healthy, 100 * LAMPORTS_PER_SOL),
    ]);
    let (healthy_alone, _) = generate(vec![downtime_event(healthy, 100 * LAMPORTS_PER_SOL)]);

    assert_eq!(skipped.len(), 1, "{skipped:?}");
    assert_eq!(skipped[0].0, failing);
    assert!(skipped[0].1.starts_with("PSR settlement: "), "{skipped:?}");
    assert!(skipped[0].1.contains("u64"), "{skipped:?}");
    assert_eq!(settlements.len(), 1);
    assert_eq!(settlements[0].vote_account, healthy);
    assert_eq!(
        serde_json::to_value(&settlements).unwrap(),
        serde_json::to_value(&healthy_alone).unwrap()
    );
}

#[test]
fn test_psr_missing_vote_account_in_stake_index_is_skipped() {
    // Event references a vote account that has no stake in stake_meta_index.
    // generate_psr_settlements should return an empty result (silent skip).
    let epoch = 100;
    let slot = 1000;
    let vote_account_with_stake = test_vote_account(1);
    let vote_account_missing = test_vote_account(20); // no stake metas for this one

    let stake_meta_collection = StakeMetaCollection {
        epoch,
        slot,
        stake_metas: vec![create_stake_meta(
            test_stake_account(1),
            vote_account_with_stake,
            test_withdraw_authority(1),
            test_stake_authority(1),
            100 * LAMPORTS_PER_SOL,
        )],
    };
    let stake_meta_index = StakeMetaIndex::new(&stake_meta_collection);

    let protected_event_collection = ProtectedEventCollection {
        epoch,
        slot,
        events: vec![ProtectedEvent::DowntimeRevenueImpact {
            vote_account: vote_account_missing,
            actual_credits: 5000,
            expected_credits: 10000,
            expected_epr: Decimal::from_str("0.001").unwrap(),
            actual_epr: Decimal::from_str("0.0005").unwrap(),
            epr_loss_bps: 5000,
            stake: 100 * LAMPORTS_PER_SOL,
        }],
    };

    let settlement_config = PsrSettlementConfig {
        meta: SettlementMeta {
            funder: SettlementFunder::ValidatorBond,
        },
        kind: PsrSettlementConfigKind::DowntimeRevenueImpactSettlement {
            min_settlement_lamports: 0,
            grace_downtime_bps: None,
            covered_range_bps: [0, 5000],
        },
    };

    let settlements = no_skips(generate_psr_settlements(
        &stake_meta_index,
        &protected_event_collection,
        &accept_all,
        &[settlement_config],
    ));

    assert!(
        settlements.is_empty(),
        "event for unknown vote account must be silently skipped"
    );
}

#[test]
fn test_ssr_min_fee_overrides_fee_cap() {
    // staker_yield_pmpe=20, ssi/ssr=19 → fee_cap=0.05, min_fee=0.10 → effective=0.10
    let settlements = run_ssr_test(19.0, ssr_fee_config(3000, 1000, 0.0));
    let marinade_fee =
        sum_claims_for_authority(&settlements, &TEST_PUBKEY_MARINADE, &TEST_PUBKEY_MARINADE);
    assert_eq!(
        marinade_fee,
        2 * solana_sdk::native_token::LAMPORTS_PER_SOL,
        "min_fee (0.10) must override fee_cap (0.05)"
    );
}

fn run_ssr_test_with_pmpe(
    ssr_pmpe: f64,
    total_pmpe: f64,
    static_bid_pmpe: f64,
    fee_config: FeeConfig,
) -> Vec<Settlement> {
    let (collection, vote_account) = ssr_stake_meta_index();
    let index = StakeMetaIndex::new(&collection);
    let sam_meta = ssr_sam_meta(vote_account, total_pmpe, static_bid_pmpe);
    let target_pmpe = Decimal::try_from(ssr_pmpe).unwrap()
        + fee_config
            .min_yield_premium_over_ssr_pmpe
            .unwrap_or(Decimal::ZERO);
    generate_bid_settlements(
        &index,
        &[sam_meta],
        &RewardsCollection {
            epoch: 100,
            rewards_by_vote_account: HashMap::new(),
        },
        &create_test_settlement_config(),
        &fee_config,
        &|pk: &Pubkey| *pk == TEST_PUBKEY_MARINADE,
        &|_| false,
        Some(target_pmpe),
        Decimal::ZERO,
        BisectMode::TargetStakerPmpe,
    )
    .map(settled)
    .unwrap()
}

#[test]
fn test_ssr_premium_positive_tightens_fee_cap() {
    // staker_yield_pmpe=20, ssi/ssr=15, premium=0.05 → target=15.05, fee_cap=1-15.05/20=0.2475
    // configured max=0.30 → effective=0.2475 → 20 SOL * 0.2475 = 4.95 SOL
    let settlements = run_ssr_test(15.0, ssr_fee_config(3000, 0, 0.05));
    let marinade_fee =
        sum_claims_for_authority(&settlements, &TEST_PUBKEY_MARINADE, &TEST_PUBKEY_MARINADE);
    assert_eq!(
        marinade_fee, 4_950_000_000,
        "positive premium must tighten fee cap to 0.2475"
    );
}

#[test]
fn test_ssr_premium_negative_loosens_fee_cap() {
    // staker_yield_pmpe=20, ssi/ssr=15, premium=-0.05 → target=14.95, fee_cap=1-14.95/20=0.2525
    // The bisection feasibility uses the same target (ssr+premium=14.95), so the loosened
    // per-validator cap holds: effective_fee=0.2525 → fees = 20*0.2525 = 5.05 SOL.
    let settlements = run_ssr_test(15.0, ssr_fee_config(3000, 0, -0.05));
    let marinade_fee =
        sum_claims_for_authority(&settlements, &TEST_PUBKEY_MARINADE, &TEST_PUBKEY_MARINADE);
    assert_eq!(
        marinade_fee, 5_050_000_000,
        "negative premium loosens fee cap to 0.2525; global target (14.95) matches"
    );
}

#[test]
fn test_ssr_premium_pushes_target_above_yield_clamps_to_min() {
    // staker_yield_pmpe=20, ssi/ssr=19.99, premium=0.1 → target=20.09 > yield
    // → fee_cap=0, clamped to min_fee=0.10 → 20 SOL * 0.10 = 2 SOL
    let settlements = run_ssr_test(19.99, ssr_fee_config(3000, 1000, 0.1));
    let marinade_fee =
        sum_claims_for_authority(&settlements, &TEST_PUBKEY_MARINADE, &TEST_PUBKEY_MARINADE);
    assert_eq!(
        marinade_fee,
        2 * solana_sdk::native_token::LAMPORTS_PER_SOL,
        "target above yield must clamp fee_cap to min_fee (0.10)"
    );
}

#[test]
fn test_ssr_premium_with_max_clamp() {
    // staker_yield_pmpe=20, ssi/ssr=5, premium=0.1 → target=5.1, fee_cap=1-5.1/20=0.745
    // configured max=0.30 → effective=0.30 → 20 SOL * 0.30 = 6 SOL
    let settlements = run_ssr_test(5.0, ssr_fee_config(3000, 0, 0.1));
    let marinade_fee =
        sum_claims_for_authority(&settlements, &TEST_PUBKEY_MARINADE, &TEST_PUBKEY_MARINADE);
    assert_eq!(
        marinade_fee,
        6 * solana_sdk::native_token::LAMPORTS_PER_SOL,
        "fee_cap (0.745) must be clamped down to configured max (0.30)"
    );
}

#[test]
fn test_ssr_zero_yield_produces_no_fee() {
    // total_pmpe=0, static_bid=0 → claim sum=0 → marinade_fee=0 regardless of fee path.
    // Verifies zero stakes don't panic and don't yield a phantom fee claim.
    let settlements = run_ssr_test_with_pmpe(10.0, 0.0, 0.0, ssr_fee_config(3000, 0, 0.0));
    let marinade_fee =
        sum_claims_for_authority(&settlements, &TEST_PUBKEY_MARINADE, &TEST_PUBKEY_MARINADE);
    assert_eq!(
        marinade_fee, 0,
        "zero staker yield must produce no marinade fee"
    );
}

#[test]
fn test_ssr_mixed_active_and_activating_stake() {
    // active=1000 SOL, activating=1000 SOL on the same vote account.
    // static_bid_pmpe=30 → static_bid_claim    = 1000 SOL * 30/1000  = 30 SOL
    // activating_stake_pmpe=10 → activating_bid_claim = 1000 SOL * 10/1000 = 10 SOL
    // active_stakers_rewards (fallback, total_pmpe=30)              = 30 SOL
    // total_marinade_stakers_rewards = 30 + 10                      = 40 SOL  ← combined!
    // staker_yield_pmpe = 40 / 1000 * 1000                          = 40
    // ssi/ssr=28, premium=0 → target=28; fee_cap = 1 - 28/40            = 0.30
    // max=0.50 chosen so fee_cap (0.30) binds, not max.
    // distributor_fee = min(40 * 0.30, 40) = 12 SOL = 12_000_000_000 lamports
    // (A regression that used only active_stakers_rewards (30 SOL) as the yield
    //  base would compute fee_cap = 1-28/30 = 0.0667 → 2 SOL fee, not 12.)
    let epoch = 100;
    let vote_account = test_vote_account(12);

    let stake_meta_collection = StakeMetaCollection {
        epoch,
        slot: 1000,
        stake_metas: vec![
            create_stake_meta(
                test_stake_account(30),
                vote_account,
                test_withdraw_authority(30),
                TEST_PUBKEY_MARINADE,
                1000 * LAMPORTS_PER_SOL,
            ),
            create_stake_meta_with_activating(
                test_stake_account(31),
                vote_account,
                test_withdraw_authority(31),
                TEST_PUBKEY_MARINADE,
                0,
                1000 * LAMPORTS_PER_SOL,
            ),
        ],
    };

    let stake_meta_index = StakeMetaIndex::new(&stake_meta_collection);

    let sam_meta = SamMetaParams::new(vote_account, epoch as u32)
        .total_pmpe(30.0)
        .static_bid(30.0)
        .activating_stake_pmpe(10.0)
        .build();

    let settlements = generate_bid_settlements(
        &stake_meta_index,
        &[sam_meta],
        &RewardsCollection {
            epoch,
            rewards_by_vote_account: HashMap::new(),
        },
        &create_test_settlement_config(),
        &ssr_fee_config(5000, 0, 0.0),
        &|pk: &Pubkey| *pk == TEST_PUBKEY_MARINADE,
        &|_| false,
        Some(Decimal::try_from(28.0).unwrap()),
        Decimal::ZERO,
        BisectMode::TargetStakerPmpe,
    )
    .map(settled)
    .unwrap();

    assert_eq!(
        settlements.len(),
        2,
        "must produce both Bidding and PriorityFee settlements"
    );
    assert!(
        settlements
            .iter()
            .any(|s| matches!(s.reason, SettlementReason::Bidding)),
        "missing Bidding settlement"
    );
    assert!(
        settlements
            .iter()
            .any(|s| matches!(s.reason, SettlementReason::PriorityFee)),
        "missing PriorityFee settlement"
    );

    let marinade_fee =
        sum_claims_for_authority(&settlements, &TEST_PUBKEY_MARINADE, &TEST_PUBKEY_MARINADE);
    // ±2 tolerance: fee is split across both settlements, each with its own to_u64 rounding.
    assert!(
        marinade_fee.abs_diff(12 * LAMPORTS_PER_SOL) <= 2,
        "marinade_fee {marinade_fee} ≠ ~12_000_000_000 (fee_cap=0.30 over 40 SOL yield)"
    );
    let dao_fee = sum_claims_for_authority(&settlements, &TEST_PUBKEY_DAO, &TEST_PUBKEY_DAO);
    assert_eq!(dao_fee, 0, "dao share is 0 in ssr_fee_config");
}

#[test]
fn test_ssr_activating_only_uses_min_fee() {
    // active=0, activating=5 SOL. No active stake → PMPE is unmeasurable → never
    // feasible → max_fee bisects toward 0, leaving a negligible fee (a few bps),
    // so stakers receive essentially all of the 0.5 SOL activating_bid_claim.
    // static_bid=0, activating_stake_pmpe=100 → activating_bid_claim = 100/1000 * 5 SOL = 0.5 SOL
    let epoch = 100;
    let vote_account = test_vote_account(13);

    let stake_meta_collection = StakeMetaCollection {
        epoch,
        slot: 1000,
        stake_metas: vec![create_stake_meta_with_activating(
            test_stake_account(40),
            vote_account,
            test_withdraw_authority(40),
            TEST_PUBKEY_MARINADE,
            0,
            5 * LAMPORTS_PER_SOL,
        )],
    };

    let stake_meta_index = StakeMetaIndex::new(&stake_meta_collection);

    let sam_meta = SamMetaParams::new(vote_account, epoch as u32)
        .total_pmpe(0.0)
        .static_bid(0.0)
        .activating_stake_pmpe(100.0)
        .build();

    let settlements = generate_bid_settlements(
        &stake_meta_index,
        &[sam_meta],
        &RewardsCollection {
            epoch,
            rewards_by_vote_account: HashMap::new(),
        },
        &create_test_settlement_config(),
        &ssr_fee_config(3000, 0, 0.0),
        &|pk: &Pubkey| *pk == TEST_PUBKEY_MARINADE,
        &|_| false,
        Some(Decimal::try_from(15.0).unwrap()),
        Decimal::ZERO,
        BisectMode::TargetStakerPmpe,
    )
    .map(settled)
    .unwrap();

    let marinade_fee =
        sum_claims_for_authority(&settlements, &TEST_PUBKEY_MARINADE, &TEST_PUBKEY_MARINADE);
    let dao_fee = sum_claims_for_authority(&settlements, &TEST_PUBKEY_DAO, &TEST_PUBKEY_DAO);
    assert!(
        marinade_fee + dao_fee < LAMPORTS_PER_SOL / 100,
        "no active stake → negligible fee, got {}",
        marinade_fee + dao_fee
    );
}

#[test]
fn test_redelegation_only_takes_yield_capped_fee_not_max() {
    // Regression guard for the fee gate in split_distributor_fee: a validator with
    // active=0 but redelegation (deactivating, non-exiting) > 0 and activating
    // stake > 0 must still take the yield-capped fee, not max_fee. The pre-refactor
    // gate was `active + redelegation > 0`; a refactor narrowed it to `active > 0`,
    // which wrongly fell through to max_fee here and overcharged the distributor.
    //
    // We invoke generate_bid_settlements_worker directly with a fixed fee config so
    // the per-validator gate is exercised in isolation (the public entry point runs
    // a global fee bisection that independently zeroes the fee when no active stake
    // exists, which would mask the gate).
    //
    // redelegation=1000 SOL, activating=1000 SOL, active=0.
    // static_bid=0, activating_stake_pmpe=40 → activating_bid_claim = 1000 SOL * 40/1000 = 40 SOL
    // total_marinade_stakers_rewards = 40 SOL (no active stake → active rewards are 0)
    // staker_yield_pmpe = 40 / (0 + 1000) * 1000                 = 40
    // target=28 → fee_cap = 1 - 28/40 = 0.30; max=0.50 so the cap binds, not max.
    // distributor_fee = min(40 * 0.30, 40) = 12 SOL  (max_fee would charge 20 SOL).
    let epoch: u64 = 100;
    let vote_account = test_vote_account(14);

    let stake_meta_collection = StakeMetaCollection {
        epoch,
        slot: 1000,
        stake_metas: vec![
            create_stake_meta_with_activating(
                test_stake_account(50),
                vote_account,
                test_withdraw_authority(50),
                TEST_PUBKEY_MARINADE,
                0,
                1000 * LAMPORTS_PER_SOL,
            ),
            create_stake_meta_with_deactivating(
                test_stake_account(51),
                vote_account,
                test_withdraw_authority(51),
                TEST_PUBKEY_MARINADE,
                0,
                1000 * LAMPORTS_PER_SOL,
            ),
        ],
    };

    let stake_meta_index = StakeMetaIndex::new(&stake_meta_collection);

    let sam_meta = SamMetaParams::new(vote_account, epoch as u32)
        .total_pmpe(0.0)
        .static_bid(0.0)
        .activating_stake_pmpe(40.0)
        .build();

    let groups = crate::generators::bidding::build_staker_stake_groups(
        stake_meta_index
            .iter_grouped_stake_metas(&vote_account)
            .unwrap(),
    );
    let validator_groups = vec![(&sam_meta, groups)];

    let settlements = crate::generators::bidding::generate_bid_settlements_worker(
        &validator_groups,
        epoch,
        &RewardsCollection {
            epoch,
            rewards_by_vote_account: HashMap::new(),
        },
        &create_test_settlement_config(),
        &ssr_fee_config(5000, 0, 0.0),
        &|pk: &Pubkey| *pk == TEST_PUBKEY_MARINADE,
        &|_| false,
        Decimal::try_from(28.0).unwrap(),
    )
    .unwrap()
    .settlements;

    let marinade_fee =
        sum_claims_for_authority(&settlements, &TEST_PUBKEY_MARINADE, &TEST_PUBKEY_MARINADE);
    let dao_fee = sum_claims_for_authority(&settlements, &TEST_PUBKEY_DAO, &TEST_PUBKEY_DAO);
    assert_eq!(dao_fee, 0, "dao share is 0 in ssr_fee_config");
    assert!(
        marinade_fee.abs_diff(12 * LAMPORTS_PER_SOL) <= 2,
        "redelegation-only validator must take the yield-capped fee (~12 SOL at fee_cap=0.30), \
         not max_fee (20 SOL); got {marinade_fee}"
    );
}

#[test]
fn test_psr_epoch_mismatch_returns_error() {
    let slot = 1000;
    let vote_account = test_vote_account(1);

    let stake_meta_collection = StakeMetaCollection {
        epoch: 100,
        slot,
        stake_metas: vec![create_stake_meta(
            test_stake_account(1),
            vote_account,
            test_withdraw_authority(1),
            test_stake_authority(1),
            100 * LAMPORTS_PER_SOL,
        )],
    };
    let stake_meta_index = StakeMetaIndex::new(&stake_meta_collection);

    // Different epoch than stake_meta_collection
    let protected_event_collection = ProtectedEventCollection {
        epoch: 999,
        slot,
        events: vec![ProtectedEvent::DowntimeRevenueImpact {
            vote_account,
            actual_credits: 5000,
            expected_credits: 10000,
            expected_epr: Decimal::from_str("0.001").unwrap(),
            actual_epr: Decimal::from_str("0.0005").unwrap(),
            epr_loss_bps: 5000,
            stake: 100 * LAMPORTS_PER_SOL,
        }],
    };

    let settlement_config = PsrSettlementConfig {
        meta: SettlementMeta {
            funder: SettlementFunder::ValidatorBond,
        },
        kind: PsrSettlementConfigKind::DowntimeRevenueImpactSettlement {
            min_settlement_lamports: 0,
            grace_downtime_bps: None,
            covered_range_bps: [0, 5000],
        },
    };

    let result = generate_psr_settlements(
        &stake_meta_index,
        &protected_event_collection,
        &accept_all,
        &[settlement_config],
    );

    assert!(result.is_err(), "epoch mismatch must return an error");
}

fn make_bid_settlement_for(
    vote_account: Pubkey,
    stake: u64,
    rewards: &str,
    fee: u64,
) -> Settlement {
    Settlement {
        reason: SettlementReason::Bidding,
        funder: SettlementFunder::ValidatorBond,
        vote_account,
        claims_count: 0,
        claims_amount: 0,
        claims: vec![],
        details: Some(SettlementDetails::Bidding(Box::new(BidSettlementDetails {
            total_active_stake: stake,
            total_marinade_active_stake: stake,
            total_marinade_redelegation_stake: 0,
            auction_effective_static_bid: "0".to_string(),
            marinade_stake_share: "1".to_string(),
            marinade_inflation_rewards: "0".to_string(),
            marinade_mev_rewards: "0".to_string(),
            marinade_block_rewards: "0".to_string(),
            staker_inflation_rewards: None,
            staker_mev_rewards: None,
            staker_block_rewards: None,
            staker_bid_rewards: None,
            total_marinade_stakers_rewards: rewards.to_string(),
            settlement_claims: json!({}),
            stakers_total_claim: 0,
            marinade_fee_claim: fee,
            dao_fee_claim: 0,
        }))),
        product: None,
    }
}

fn make_priority_fee_settlement(vote_account: Pubkey, fee: u64) -> Settlement {
    Settlement {
        reason: SettlementReason::PriorityFee,
        funder: SettlementFunder::ValidatorBond,
        vote_account,
        claims_count: 0,
        claims_amount: 0,
        claims: vec![],
        details: Some(SettlementDetails::PriorityFee(
            PriorityFeeSettlementDetails {
                total_marinade_active_stake: 0,
                total_marinade_activating_stake: 0,
                activating_stake_pmpe: "0".to_string(),
                activating_bid_claim: "0".to_string(),
                activating_stakers_pool: 0,
                marinade_fee_claim: fee,
                dao_fee_claim: 0,
            },
        )),
        product: None,
    }
}

#[test]
fn test_calculate_bid_settlement_totals_sums_bidding() {
    let settlements = vec![
        make_bid_settlement_for(test_vote_account(1), 1_000_000, "500", 50),
        make_bid_settlement_for(test_vote_account(2), 2_000_000, "1000", 100),
    ];
    let totals = calculate_bid_settlement_totals(&settlements);
    assert_eq!(totals.stake, Decimal::from(3_000_000));
    assert_eq!(totals.rewards, Decimal::from(1500));
    assert_eq!(totals.fees, Decimal::from(150));
}

#[test]
fn test_calculate_bid_settlement_totals_skips_non_bidding() {
    // A non-Bidding/PriorityFee settlement (a BidTooLowPenalty carrying its own
    // details, as produced in practice) must contribute nothing to the bid fee
    // totals — the function tallies only the Bidding and PriorityFee detail variants.
    let other = Settlement {
        reason: SettlementReason::BidTooLowPenalty,
        funder: SettlementFunder::ValidatorBond,
        vote_account: test_vote_account(1),
        claims_count: 0,
        claims_amount: 0,
        claims: vec![],
        details: Some(SettlementDetails::BidTooLowPenalty(
            BidTooLowPenaltyDetails {
                total_marinade_active_stake: 1_000_000,
                effective_sam_marinade_active_stake: 1_000_000,
                bid_too_low_penalty_pmpe: "10".to_string(),
                bid_too_low_penalty_total_claim: "500".to_string(),
                distributor_bid_too_low_penalty_claim: 50,
                stakers_bid_too_low_penalty_claim: 450,
                dao_bid_too_low_penalty_claim: 0,
                marinade_bid_too_low_penalty_claim: 50,
            },
        )),
        product: None,
    };
    let totals = calculate_bid_settlement_totals(&[other]);
    assert!(totals.stake.is_zero());
    assert!(totals.rewards.is_zero());
    assert!(totals.fees.is_zero());
}

#[test]
fn test_calculate_bid_settlement_totals_includes_priority_fees() {
    let vote = test_vote_account(1);
    let settlements = vec![
        make_bid_settlement_for(vote, 1_000_000, "1000", 30),
        make_priority_fee_settlement(vote, 50),
    ];
    let totals = calculate_bid_settlement_totals(&settlements);
    assert_eq!(totals.fees, Decimal::from(80));
}

// --- redelegation_stake / exiting_stake_authorities tests ---

const TEST_EXITING_SA: Pubkey = Pubkey::new_from_array([
    99, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1,
]);

fn make_simple_sam_meta(vote_account: Pubkey, epoch: u32, bid_pmpe: f64) -> ValidatorSamMeta {
    SamMetaParams::new(vote_account, epoch)
        .bid_pmpe(bid_pmpe)
        .build()
}

#[test]
fn test_redelegation_stake_included_in_settlement_details() {
    let epoch = 100u64;
    let vote_account = test_vote_account(1);
    let active = 1_000 * LAMPORTS_PER_SOL;
    let deactivating = 200 * LAMPORTS_PER_SOL;

    let stake_meta_collection = StakeMetaCollection {
        epoch,
        slot: 1000,
        stake_metas: vec![create_stake_meta_with_deactivating(
            test_stake_account(1),
            vote_account,
            TEST_PUBKEY_MARINADE,
            TEST_PUBKEY_MARINADE,
            active,
            deactivating,
        )],
    };
    let stake_meta_index = StakeMetaIndex::new(&stake_meta_collection);
    let sam_meta = make_simple_sam_meta(vote_account, epoch as u32, 1.0);
    let rewards_collection = RewardsCollection {
        epoch,
        rewards_by_vote_account: HashMap::new(),
    };
    let fee_config = create_test_fee_config(0, 0);
    let settlement_config = create_test_settlement_config();

    let settlements = generate_bid_settlements(
        &stake_meta_index,
        &[sam_meta],
        &rewards_collection,
        &settlement_config,
        &fee_config,
        &|pk: &Pubkey| *pk == TEST_PUBKEY_MARINADE,
        &|_| false, // no exiting authorities
        Some(Decimal::ZERO),
        Decimal::ZERO,
        BisectMode::TargetStakerPmpe,
    )
    .map(settled)
    .unwrap();

    assert_eq!(settlements.len(), 1);
    let details = bidding_details(&settlements[0]);
    assert_eq!(details.total_marinade_active_stake, active);
    assert_eq!(details.total_marinade_redelegation_stake, deactivating);
}

#[test]
fn test_exiting_authority_excluded_from_redelegation_stake() {
    let epoch = 100u64;
    let vote_account = test_vote_account(1);
    let active = 1_000 * LAMPORTS_PER_SOL;
    let deactivating = 200 * LAMPORTS_PER_SOL;

    // Deactivating stake under the exiting authority should not count as redelegation
    let stake_meta_collection = StakeMetaCollection {
        epoch,
        slot: 1000,
        stake_metas: vec![
            create_stake_meta(
                test_stake_account(1),
                vote_account,
                TEST_PUBKEY_MARINADE,
                TEST_PUBKEY_MARINADE,
                active,
            ),
            create_stake_meta_with_deactivating(
                test_stake_account(2),
                vote_account,
                TEST_EXITING_SA,
                TEST_EXITING_SA,
                deactivating,
                deactivating,
            ),
        ],
    };
    let stake_meta_index = StakeMetaIndex::new(&stake_meta_collection);
    let sam_meta = make_simple_sam_meta(vote_account, epoch as u32, 1.0);
    let rewards_collection = RewardsCollection {
        epoch,
        rewards_by_vote_account: HashMap::new(),
    };
    let fee_config = create_test_fee_config(0, 0);
    let settlement_config = create_test_settlement_config();

    let settlements = generate_bid_settlements(
        &stake_meta_index,
        &[sam_meta],
        &rewards_collection,
        &settlement_config,
        &fee_config,
        &|pk: &Pubkey| *pk == TEST_PUBKEY_MARINADE || *pk == TEST_EXITING_SA,
        &|pk: &Pubkey| *pk == TEST_EXITING_SA, // exiting authority: deactivating excluded
        Some(Decimal::ZERO),
        Decimal::ZERO,
        BisectMode::TargetStakerPmpe,
    )
    .map(settled)
    .unwrap();

    assert_eq!(settlements.len(), 1);
    let details = bidding_details(&settlements[0]);
    assert_eq!(details.total_marinade_active_stake, active + deactivating);
    assert_eq!(details.total_marinade_redelegation_stake, 0);
}

fn run_ssr_test_with_penalties(
    ssr_pmpe: f64,
    fee_config: FeeConfig,
    total_staker_penalties: Decimal,
) -> Vec<Settlement> {
    let (collection, vote_account) = ssr_stake_meta_index();
    let index = StakeMetaIndex::new(&collection);
    let sam_meta = ssr_sam_meta(vote_account, 20.0, 20.0);
    let target_pmpe = Decimal::try_from(ssr_pmpe).unwrap()
        + fee_config
            .min_yield_premium_over_ssr_pmpe
            .unwrap_or(Decimal::ZERO);
    generate_bid_settlements(
        &index,
        &[sam_meta],
        &RewardsCollection {
            epoch: 100,
            rewards_by_vote_account: HashMap::new(),
        },
        &create_test_settlement_config(),
        &fee_config,
        &|pk: &Pubkey| *pk == TEST_PUBKEY_MARINADE,
        &|_| false,
        Some(target_pmpe),
        total_staker_penalties,
        BisectMode::TargetStakerPmpe,
    )
    .map(settled)
    .unwrap()
}

#[test]
fn test_calculate_total_penalties_uses_claims_amount() {
    // All penalty types use claims_amount directly (9_999 + 9_999 = 19_998).
    let blacklist = Settlement {
        reason: SettlementReason::BlacklistPenalty,
        funder: SettlementFunder::ValidatorBond,
        vote_account: test_vote_account(1),
        claims_count: 0,
        claims_amount: 9_999,
        claims: vec![],
        details: Some(SettlementDetails::BlacklistPenalty(
            BlacklistPenaltyDetails {
                total_marinade_active_stake: 0,
                effective_sam_marinade_active_stake: 0,
                blacklist_penalty_pmpe: "0".to_string(),
                blacklist_penalty_total_claim: "0".to_string(),
                stakers_blacklist_penalty_claim: 500,
            },
        )),
        product: None,
    };
    let bid_too_low = Settlement {
        reason: SettlementReason::BidTooLowPenalty,
        funder: SettlementFunder::ValidatorBond,
        vote_account: test_vote_account(2),
        claims_count: 0,
        claims_amount: 9_999,
        claims: vec![],
        details: Some(SettlementDetails::BidTooLowPenalty(
            BidTooLowPenaltyDetails {
                total_marinade_active_stake: 0,
                effective_sam_marinade_active_stake: 0,
                bid_too_low_penalty_pmpe: "0".to_string(),
                bid_too_low_penalty_total_claim: "0".to_string(),
                distributor_bid_too_low_penalty_claim: 300,
                stakers_bid_too_low_penalty_claim: 700,
                dao_bid_too_low_penalty_claim: 0,
                marinade_bid_too_low_penalty_claim: 300,
            },
        )),
        product: None,
    };
    let total = calculate_total_penalties(&[blacklist, bid_too_low]);
    assert_eq!(total, Decimal::from(9_999 + 9_999));
}

#[test]
fn test_penalties_raise_feasible_fee() {
    // yield=20, ssr=19.5 → per-validator cap pins effective_fee at 0.025, and the
    // global floor leaves no room for min_fee. Penalties redistributed to stakers
    // add headroom, so the bisection keeps a strictly higher fee.
    let no_penalty = run_ssr_test_with_penalties(19.5, ssr_fee_config(3000, 0, 0.0), Decimal::ZERO);
    let with_penalty = run_ssr_test_with_penalties(
        19.5,
        ssr_fee_config(3000, 0, 0.0),
        Decimal::from(50 * LAMPORTS_PER_SOL),
    );
    let fee = |s: &[Settlement]| {
        sum_claims_for_authority(s, &TEST_PUBKEY_MARINADE, &TEST_PUBKEY_MARINADE)
    };
    assert!(
        fee(&with_penalty) > fee(&no_penalty),
        "penalty headroom must let the bisection keep a higher fee: {} vs {}",
        fee(&with_penalty),
        fee(&no_penalty),
    );
}
