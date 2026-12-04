use crate::bond_products::{find_bond_products, FindBondProductsArgs};
use crate::cli_result::CliError;
use crate::{
    bonds::get_bonds_for_config,
    config::get_config,
    settlements::get_settlements_for_config,
    stake_accounts::{collect_stake_accounts, get_clock, is_locked, CollectedStakeAccounts},
    withdraw_requests::get_withdraw_requests,
};
use solana_client::nonblocking::rpc_client::RpcClient;
use solana_sdk::clock::Clock;
use solana_sdk::pubkey::Pubkey;
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};
use validator_bonds::state::bond_product::{
    CommissionProductConfig, ProductType, ProductTypeConfig,
};
use validator_bonds::state::withdraw_request::WithdrawRequest;
use validator_bonds::state::{
    bond::Bond,
    config::{find_bonds_withdrawer_authority, Config},
};
use validator_bonds::utils::minimal_size_stake_account;

#[derive(Default, Clone, Debug)]
pub struct Funds {
    pub funded_amount: u64,
    pub effective_amount: u64,
    pub fundable_amount: u64,
    pub remaining_witdraw_request_amount: u64,
    pub remainining_settlement_claim_amount: u64,
}

// Only u64::MAX is reinterpreted: it is the CLI's "withdraw everything" encoding, not an amount.
// Every other request is reported verbatim, as it was before the bonds/settlements refactor.
fn outstanding_withdraw_amount(requested: u64, withdrawn: u64, available: u64) -> u64 {
    if requested == u64::MAX {
        return available;
    }
    requested.saturating_sub(withdrawn)
}

// Funds come only from unlocked bond-staked stake; settlement stake is counted to offset its claim.
fn delegated_unlocked_stake(
    stake_accounts: CollectedStakeAccounts,
    clock: &Clock,
    withdraw_authority: &Pubkey,
    settlement_stakers: &HashSet<(Pubkey, Pubkey)>,
    config: &Config,
) -> Vec<(Pubkey, u64, u64)> {
    let mut delegated_stake: Vec<(Pubkey, u64, u64)> = vec![];
    let mut locked_accounts = 0usize;
    let mut locked_lamports = 0u64;
    let mut foreign_staked_accounts = 0usize;
    let mut foreign_staked_lamports = 0u64;
    for (pubkey, lamports_available, stake_account) in stake_accounts {
        if is_locked(&stake_account, clock) {
            log::debug!("Lockup is in force {pubkey}, not counted as bond funds");
            locked_accounts += 1;
            locked_lamports += lamports_available;
            continue;
        }
        let (Some(meta), Some(delegation)) = (stake_account.meta(), stake_account.delegation())
        else {
            continue;
        };
        let authorized = meta.authorized;
        if authorized.staker != *withdraw_authority
            && !settlement_stakers.contains(&(delegation.voter_pubkey, authorized.staker))
        {
            log::debug!(
                "Staker {} of {pubkey} is neither the bonds authority nor a settlement of its vote account, not counted as bond funds",
                authorized.staker
            );
            foreign_staked_accounts += 1;
            foreign_staked_lamports += lamports_available;
            continue;
        }
        let fundable = if authorized.staker == *withdraw_authority {
            lamports_available.saturating_sub(minimal_size_stake_account(&meta, config))
        } else {
            0
        };
        delegated_stake.push((delegation.voter_pubkey, lamports_available, fundable));
    }
    if locked_accounts > 0 {
        log::warn!(
            "{locked_accounts} stake accounts ({locked_lamports} lamports) with a lockup in force, not counted as bond funds"
        );
    }
    if foreign_staked_accounts > 0 {
        log::warn!(
            "{foreign_staked_accounts} stake accounts ({foreign_staked_lamports} lamports) staked by neither the bonds authority nor a live settlement of their vote account, not counted as bond funds"
        );
    }
    delegated_stake
}

fn aggregate_funds(
    delegated_stake: &[(Pubkey, u64, u64)],
    withdraw_requests: &[(Pubkey, u64, u64)],
    settlement_claims: &[(Pubkey, u64)],
) -> HashMap<Pubkey, Funds> {
    let mut validator_funds: HashMap<Pubkey, Funds> = HashMap::new();

    for (vote_account, lamports, fundable) in delegated_stake {
        let funds = validator_funds.entry(*vote_account).or_default();
        funds.funded_amount += *lamports;
        funds.effective_amount += *lamports;
        funds.fundable_amount += *fundable;
    }

    // Before the withdraw loop: settlement-funded stake is not withdrawable, so a "withdraw
    // everything" request must not report it as available.
    for (vote_account, claim) in settlement_claims {
        let funds = validator_funds.entry(*vote_account).or_default();
        funds.remainining_settlement_claim_amount += *claim;
        funds.effective_amount = funds.effective_amount.saturating_sub(*claim);
    }

    for (vote_account, requested, withdrawn) in withdraw_requests {
        let funds = validator_funds.entry(*vote_account).or_default();
        let outstanding =
            outstanding_withdraw_amount(*requested, *withdrawn, funds.effective_amount);
        funds.remaining_witdraw_request_amount += outstanding;
        funds.effective_amount = funds.effective_amount.saturating_sub(outstanding);
    }

    validator_funds
}

pub async fn collect_validator_bonds_with_funds(
    rpc_client: Arc<RpcClient>,
    config_address: Pubkey,
) -> Result<Vec<(Pubkey, Bond, Funds, CommissionProductConfig)>, CliError> {
    let (withdraw_authority, _) = find_bonds_withdrawer_authority(&config_address);
    log::info!("Config withdraw authority: {withdraw_authority:?}");

    let bonds: HashMap<_, _> = get_bonds_for_config(rpc_client.clone(), &config_address)
        .await
        .map_err(CliError::retry_able)?
        .into_iter()
        .collect();
    let stake_accounts =
        collect_stake_accounts(rpc_client.clone(), Some(&withdraw_authority), None)
            .await
            .map_err(CliError::retry_able)?;
    let settlements = get_settlements_for_config(rpc_client.clone(), &config_address).await?;
    let config = get_config(rpc_client.clone(), config_address)
        .await
        .map_err(CliError::retry_able)?;
    let withdraw_requests: Vec<(Pubkey, WithdrawRequest)> =
        get_withdraw_requests(rpc_client.clone())
            .await
            .map_err(CliError::retry_able)?
            .into_iter()
            .filter(|(_, wr)| bonds.contains_key(&wr.bond))
            .collect();
    let mut bond_products = HashMap::new();
    for (pubkey, pb) in find_bond_products(
        rpc_client.clone(),
        FindBondProductsArgs {
            config: Some(&config_address),
            product_type: Some(&ProductType::Commission),
            ..Default::default()
        },
    )
    .await
    .map_err(CliError::retry_able)?
    {
        if let Some((existing_pubkey, _)) = bond_products.insert(pb.bond, (pubkey, pb)) {
            return Err(CliError::critical(anyhow::anyhow!(
                "Multiple BondProducts ({existing_pubkey},{pubkey}) found for one bond"
            )));
        }
    }

    log::info!("Found bonds: {}", bonds.len());
    log::info!("Found stake accounts: {}", stake_accounts.len());
    log::info!("Found withdraw requests: {}", withdraw_requests.len());
    log::info!("Found settlements: {}", settlements.len());
    log::info!("Found bond commission products: {}", bond_products.len());

    let clock = get_clock(rpc_client.clone())
        .await
        .map_err(CliError::retry_able)?;

    let withdraw_request_amounts: Vec<(Pubkey, u64, u64)> = withdraw_requests
        .into_iter()
        .map(|(_, wr)| (wr.vote_account, wr.requested_amount, wr.withdrawn_amount))
        .collect();

    let mut settlement_claims: Vec<(Pubkey, u64)> = vec![];
    let mut settlement_stakers: HashSet<(Pubkey, Pubkey)> = HashSet::new();
    for (settlement_pubkey, settlement) in settlements {
        let bond = match bonds.get(&settlement.bond) {
            Some(bond) => bond,
            None => {
                log::error!("Bond not found for the settlement {settlement_pubkey}");
                continue;
            }
        };
        settlement_stakers.insert((bond.vote_account, settlement.staker_authority));
        settlement_claims.push((
            bond.vote_account,
            settlement
                .lamports_funded
                .saturating_sub(settlement.lamports_claimed),
        ));
    }
    let delegated_stake = delegated_unlocked_stake(
        stake_accounts,
        &clock,
        &withdraw_authority,
        &settlement_stakers,
        &config,
    );

    let validator_funds = aggregate_funds(
        &delegated_stake,
        &withdraw_request_amounts,
        &settlement_claims,
    );

    Ok(bonds
        .into_iter()
        .map(|(pubkey, bond)| {
            let funds = validator_funds
                .get(&bond.vote_account)
                .cloned()
                .unwrap_or_default();
            let commission_config = bond_products
                .get(&pubkey)
                .and_then(|(_, bp)| match &bp.config_data {
                    ProductTypeConfig::Commission(data) => Some(data.clone()),
                    _ => None,
                })
                .unwrap_or_default();
            (pubkey, bond, funds, commission_config)
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::{aggregate_funds, delegated_unlocked_stake, outstanding_withdraw_amount};
    use solana_sdk::clock::Clock;
    use solana_sdk::pubkey::Pubkey;
    use solana_stake_interface::stake_flags::StakeFlags;
    use solana_stake_interface::state::{Delegation, Meta, Stake, StakeStateV2};
    use std::collections::HashSet;
    use validator_bonds::state::config::Config;

    const EPOCH: u64 = 1078;

    fn delegated(vote_account: Pubkey, lockup_epoch: u64) -> StakeStateV2 {
        delegated_with_staker(vote_account, Pubkey::default(), lockup_epoch)
    }

    fn delegated_with_staker(
        vote_account: Pubkey,
        staker: Pubkey,
        lockup_epoch: u64,
    ) -> StakeStateV2 {
        let mut meta = Meta::default();
        meta.authorized.staker = staker;
        meta.lockup.epoch = lockup_epoch;
        StakeStateV2::Stake(
            meta,
            Stake {
                delegation: Delegation {
                    voter_pubkey: vote_account,
                    ..Default::default()
                },
                credits_observed: 0,
            },
            StakeFlags::empty(),
        )
    }

    fn clock() -> Clock {
        Clock {
            epoch: EPOCH,
            ..Default::default()
        }
    }

    #[test]
    fn locked_stake_is_not_counted_as_bond_funds() {
        let vote_account = Pubkey::new_unique();
        let stake = delegated_unlocked_stake(
            vec![
                (Pubkey::new_unique(), 100, delegated(vote_account, 0)),
                (Pubkey::new_unique(), 40, delegated(vote_account, EPOCH + 1)),
            ],
            &clock(),
            &Pubkey::default(),
            &HashSet::new(),
            &config(0),
        );
        assert_eq!(stake, vec![(vote_account, 100, 100)]);
    }

    #[test]
    fn stake_with_an_expired_lockup_is_counted() {
        let vote_account = Pubkey::new_unique();
        let stake = delegated_unlocked_stake(
            vec![(Pubkey::new_unique(), 100, delegated(vote_account, EPOCH))],
            &clock(),
            &Pubkey::default(),
            &HashSet::new(),
            &config(0),
        );
        assert_eq!(stake, vec![(vote_account, 100, 100)]);
    }

    #[test]
    fn only_stake_the_program_can_fund_from_is_counted() {
        let vote_account = Pubkey::new_unique();
        let other_vote_account = Pubkey::new_unique();
        let withdraw_authority = Pubkey::new_unique();
        let settlement_staker = Pubkey::new_unique();
        let other_settlement_staker = Pubkey::new_unique();
        let settlement_stakers: HashSet<(Pubkey, Pubkey)> = [
            (vote_account, settlement_staker),
            (other_vote_account, other_settlement_staker),
        ]
        .into_iter()
        .collect();
        let stake = delegated_unlocked_stake(
            vec![
                (
                    Pubkey::new_unique(),
                    100,
                    delegated_with_staker(vote_account, withdraw_authority, 0),
                ),
                (
                    Pubkey::new_unique(),
                    60,
                    delegated_with_staker(vote_account, settlement_staker, 0),
                ),
                (
                    Pubkey::new_unique(),
                    40,
                    delegated_with_staker(vote_account, Pubkey::new_unique(), 0),
                ),
                (
                    Pubkey::new_unique(),
                    30,
                    delegated_with_staker(vote_account, other_settlement_staker, 0),
                ),
                (
                    Pubkey::new_unique(),
                    20,
                    delegated_with_staker(other_vote_account, other_settlement_staker, 0),
                ),
            ],
            &clock(),
            &withdraw_authority,
            &settlement_stakers,
            &config(0),
        );
        assert_eq!(
            stake,
            vec![
                (vote_account, 100, 100),
                (vote_account, 60, 0),
                (other_vote_account, 20, 0)
            ]
        );
    }

    // Stake funded to a settlement keeps the bonds withdrawer authority, so it is counted into
    // `funded_amount`, but `claim_withdraw_request` refuses to withdraw it
    // (ErrorCode::StakeAccountIsFundedToSettlement). It must not be reported as withdrawable.
    #[test]
    fn settlement_reserved_stake_is_not_reported_as_withdrawable() {
        let vote_account = Pubkey::new_unique();
        let funds = aggregate_funds(
            &[(vote_account, 100, 100)],
            &[(vote_account, u64::MAX, 0)],
            &[(vote_account, 60)],
        );
        let funds = funds.get(&vote_account).unwrap();

        assert_eq!(funds.funded_amount, 100);
        assert_eq!(funds.remainining_settlement_claim_amount, 60);
        assert_eq!(
            funds.remaining_witdraw_request_amount, 40,
            "only the stake not reserved for settlements can be withdrawn",
        );
        assert_eq!(funds.effective_amount, 0);
    }

    // Only for the sentinel: a verbatim over-request is an intent, not a balance, so it does not
    // reconcile — see `request_above_available_is_still_reported_verbatim`.
    #[test]
    fn sentinel_request_reconciles_against_the_funded_amount() {
        let vote_account = Pubkey::new_unique();
        let funds = aggregate_funds(
            &[(vote_account, 100, 100)],
            &[(vote_account, u64::MAX, 0)],
            &[(vote_account, 60)],
        );
        let funds = funds.get(&vote_account).unwrap();

        assert_eq!(
            funds.remaining_witdraw_request_amount
                + funds.remainining_settlement_claim_amount
                + funds.effective_amount,
            funds.funded_amount,
            "withdrawable + settlement-reserved + effective must account for the funded stake",
        );
    }

    #[test]
    fn request_is_reported_verbatim() {
        assert_eq!(outstanding_withdraw_amount(50, 10, 100), 40);
    }

    // Deliberately NOT capped: `init_withdraw_request` never validates the amount against the
    // funded balance, so a request larger than the bond holds is a real state whose figure carried
    // information before the refactor. Reporting it verbatim keeps that behaviour.
    #[test]
    fn request_above_available_is_still_reported_verbatim() {
        assert_eq!(outstanding_withdraw_amount(150, 0, 100), 150);
    }

    #[test]
    fn withdraw_everything_reports_what_the_bond_still_holds() {
        assert_eq!(outstanding_withdraw_amount(u64::MAX, 40, 100), 100);
        assert_eq!(outstanding_withdraw_amount(u64::MAX, 0, 0), 0);
    }

    #[test]
    fn fulfilled_or_overdrawn_request_reports_zero() {
        assert_eq!(outstanding_withdraw_amount(50, 50, 100), 0);
        assert_eq!(outstanding_withdraw_amount(50, 80, 100), 0);
    }

    // The pre-refactor value for every non-sentinel request, so only u64::MAX ones change.
    #[test]
    fn only_the_sentinel_differs_from_the_pre_refactor_value() {
        for (requested, withdrawn, available) in [
            (50, 10, 100),
            (150, 0, 100),
            (50, 50, 100),
            (50, 80, 100),
            (0, 0, 100),
        ] {
            assert_eq!(
                outstanding_withdraw_amount(requested, withdrawn, available),
                requested.saturating_sub(withdrawn),
                "({requested}, {withdrawn}, {available}) must match the pre-refactor value",
            );
        }
    }

    fn config(minimum_stake_lamports: u64) -> Config {
        Config {
            admin_authority: Pubkey::default(),
            operator_authority: Pubkey::default(),
            epochs_to_claim_settlement: 0,
            withdraw_lockup_epochs: 0,
            minimum_stake_lamports,
            bonds_withdrawer_authority_bump: 0,
            pause_authority: Pubkey::default(),
            paused: false,
            slots_to_start_settlement_claiming: 0,
            min_bond_max_stake_wanted: 0,
            reserved: [0; 463],
        }
    }

    const RENT: u64 = 2_282_880;
    const MIN_STAKE: u64 = 1_000_000_000;
    const FLOOR: u64 = RENT + MIN_STAKE;

    #[allow(deprecated)]
    fn staked(vote_account: Pubkey, staker: Pubkey, lockup_epoch: u64) -> StakeStateV2 {
        let mut state = delegated_with_staker(vote_account, staker, lockup_epoch);
        if let StakeStateV2::Stake(meta, _, _) = &mut state {
            meta.rent_exempt_reserve = RENT;
        }
        state
    }

    fn stake_of(
        accounts: Vec<(u64, StakeStateV2)>,
        withdraw_authority: &Pubkey,
        settlement_stakers: &HashSet<(Pubkey, Pubkey)>,
    ) -> Vec<(Pubkey, u64, u64)> {
        delegated_unlocked_stake(
            accounts
                .into_iter()
                .map(|(lamports, state)| (Pubkey::new_unique(), lamports, state))
                .collect(),
            &clock(),
            withdraw_authority,
            settlement_stakers,
            &config(MIN_STAKE),
        )
    }

    #[test]
    fn solana_compass_shape_funds_nothing() {
        let vote_account = Pubkey::new_unique();
        let withdraw_authority = Pubkey::new_unique();
        let settlement_staker = Pubkey::new_unique();
        let settlement_stakers: HashSet<(Pubkey, Pubkey)> =
            [(vote_account, settlement_staker)].into_iter().collect();
        let stake = stake_of(
            vec![
                (FLOOR, staked(vote_account, withdraw_authority, 0)),
                (FLOOR, staked(vote_account, withdraw_authority, 0)),
                (1_334_000_000, staked(vote_account, settlement_staker, 0)),
            ],
            &withdraw_authority,
            &settlement_stakers,
        );
        let funds = aggregate_funds(&stake, &[], &[]);
        let funds = funds.get(&vote_account).unwrap();

        assert_eq!(funds.fundable_amount, 0);
        assert_eq!(funds.funded_amount, 2 * FLOOR + 1_334_000_000);
    }

    #[test]
    fn account_above_floor_counts_the_excess() {
        let vote_account = Pubkey::new_unique();
        let withdraw_authority = Pubkey::new_unique();
        let stake = stake_of(
            vec![
                (FLOOR + 5, staked(vote_account, withdraw_authority, 0)),
                (FLOOR - 1, staked(vote_account, withdraw_authority, 0)),
            ],
            &withdraw_authority,
            &HashSet::new(),
        );
        assert_eq!(
            stake,
            vec![(vote_account, FLOOR + 5, 5), (vote_account, FLOOR - 1, 0)]
        );
    }

    #[test]
    fn settlement_stake_is_not_fundable() {
        let vote_account = Pubkey::new_unique();
        let settlement_staker = Pubkey::new_unique();
        let settlement_stakers: HashSet<(Pubkey, Pubkey)> =
            [(vote_account, settlement_staker)].into_iter().collect();
        let stake = stake_of(
            vec![(10 * FLOOR, staked(vote_account, settlement_staker, 0))],
            &Pubkey::new_unique(),
            &settlement_stakers,
        );
        assert_eq!(stake, vec![(vote_account, 10 * FLOOR, 0)]);
    }

    #[test]
    fn locked_stake_is_not_fundable() {
        let vote_account = Pubkey::new_unique();
        let withdraw_authority = Pubkey::new_unique();
        let stake = stake_of(
            vec![(
                10 * FLOOR,
                staked(vote_account, withdraw_authority, EPOCH + 1),
            )],
            &withdraw_authority,
            &HashSet::new(),
        );
        assert!(stake.is_empty());
    }

    #[test]
    fn withdraw_request_does_not_reduce_fundable() {
        let vote_account = Pubkey::new_unique();
        let funds = aggregate_funds(
            &[(vote_account, 100, 40)],
            &[(vote_account, u64::MAX, 0)],
            &[],
        );
        let funds = funds.get(&vote_account).unwrap();
        assert_eq!(funds.fundable_amount, 40);
        assert_eq!(funds.effective_amount, 0);

        let funds = aggregate_funds(
            &[(vote_account, 100, 40)],
            &[(vote_account, u64::MAX, 0)],
            &[(vote_account, 30)],
        );
        assert_eq!(funds.get(&vote_account).unwrap().fundable_amount, 40);
    }

    #[test]
    fn fundable_sums_per_vote_account() {
        let vote_account = Pubkey::new_unique();
        let other_vote_account = Pubkey::new_unique();
        let withdraw_authority = Pubkey::new_unique();
        let stake = stake_of(
            vec![
                (FLOOR + 7, staked(vote_account, withdraw_authority, 0)),
                (FLOOR + 3, staked(vote_account, withdraw_authority, 0)),
                (FLOOR, staked(other_vote_account, withdraw_authority, 0)),
                (
                    FLOOR + 11,
                    staked(other_vote_account, withdraw_authority, 0),
                ),
            ],
            &withdraw_authority,
            &HashSet::new(),
        );
        let funds = aggregate_funds(&stake, &[], &[]);
        assert_eq!(funds.get(&vote_account).unwrap().fundable_amount, 10);
        assert_eq!(funds.get(&other_vote_account).unwrap().fundable_amount, 11);
    }
}
