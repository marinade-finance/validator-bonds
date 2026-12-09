use anchor_client::{DynSigner, Program};
use anyhow::anyhow;
use clap::Parser;
use log::{debug, info};
use serde::Serialize;
use settlement_common::utils::read_from_json_file;
use settlement_pipelines::arguments::{
    init_from_opts, load_pubkey, ExecutionOpts, GlobalOpts, InitializedGlobalOpts, ReportOpts,
    TipPolicyOpts,
};
use settlement_pipelines::executor::execute;
use settlement_pipelines::init::{get_executor, init_log};
use settlement_pipelines::json_data::BondSettlement;
use settlement_pipelines::reporting::{
    with_reporting_ext, PrintReportable, ReportHandler, ReportSerializable,
};
use settlement_pipelines::settlements::{
    load_expired_settlements, obtain_settlement_closing_refunds, SettlementRefundPubkeys,
};
use settlement_pipelines::stake_accounts::{
    fetch_stake_account_rent, filter_settlement_funded,
    IGNORE_DANGLING_NOT_CLOSABLE_STAKE_ACCOUNTS_LIST, STAKE_ACCOUNT_PSEUDO_RENT_EXEMPT_RESERVE,
};
use solana_cli_output::display::build_balance_message;
use solana_client::nonblocking::rpc_client::RpcClient;
use solana_sdk::pubkey::Pubkey;
use solana_sdk::signature::Keypair;
use solana_sdk::signer::Signer;
use solana_sdk::sysvar::clock::ID as clock_sysvar_id;
use solana_sdk_ids::sysvar::stake_history::ID as stake_history_sysvar_id;
use solana_stake_interface::config::ID as stake_config_id;
use solana_stake_interface::program::ID as stake_program_id;
use solana_stake_interface::state::StakeStateV2;
use solana_transaction_builder::{group, Group};
use solana_transaction_builder_executor::RunConfig;
use solana_transaction_executor::TransactionExecutor;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use validator_bonds::state::bond::Bond;
use validator_bonds::state::config::{find_bonds_withdrawer_authority, Config};
use validator_bonds::state::settlement::{
    find_settlement_claims_address, find_settlement_staker_authority, Settlement,
};
use validator_bonds::ID as validator_bonds_id;
use validator_bonds_common::bonds::get_bonds_for_pubkeys;
use validator_bonds_common::cli_result::{CliError, CliResult};
use validator_bonds_common::config::get_config;
use validator_bonds_common::constants::find_event_authority;
use validator_bonds_common::settlements::get_settlements;
use validator_bonds_common::stake_accounts::{
    collect_stake_accounts, is_locked, settlement_source, SettlementSource, StakeActivation,
};

#[derive(Parser, Debug)]
#[command(author, version, about, long_about = None)]
struct Args {
    #[clap(flatten)]
    global_opts: GlobalOpts,

    #[clap(flatten)]
    execution_opts: ExecutionOpts,

    #[clap(flatten)]
    tip_policy_opts: TipPolicyOpts,

    /// Marinade wallet where to return Marinade funded Settlements that were not claimed
    #[clap(long)]
    marinade_wallet: String,

    /// JSON data obtained from the "list-settlement" command
    #[clap(long, short = 'p')]
    listed_settlements: PathBuf,

    #[clap(flatten)]
    report_opts: ReportOpts,
}

#[tokio::main]
async fn main() -> CliResult {
    let args: Args = Args::parse();
    let mut reporting = CloseSettlementReport::report_handler();
    let result = real_main(&mut reporting, &args).await;
    with_reporting_ext::<CloseSettlementReport>(&mut reporting, result, &args.report_opts).await
}

async fn real_main(
    reporting: &mut ReportHandler<CloseSettlementReport>,
    args: &Args,
) -> anyhow::Result<()> {
    init_log(&args.global_opts);

    let InitializedGlobalOpts {
        fee_payer: fee_payer_keypair,
        operator_authority: operator_authority_keypair,
        run_config,
        tip_policy,
        rpc_client,
        program,
    } = init_from_opts(
        &args.global_opts,
        &args.execution_opts,
        &args.tip_policy_opts,
    )?;

    let marinade_wallet = load_pubkey(&args.marinade_wallet)
        .map_err(|e| anyhow!("Failed to load --marinade-wallet: {e:?}"))?;

    let config_address = args.global_opts.config.expect("--config is required");
    info!(
        "Closing Settlements and Settlement Claims and Resetting Stake Accounts for validator-bonds config: {config_address}"
    );
    let config = get_config(rpc_client.clone(), config_address)
        .await
        .map_err(CliError::retry_able)?;
    reporting.reportable.init(marinade_wallet, &config);

    let listed_settlements: Vec<BondSettlement> =
        read_from_json_file::<PathBuf, Vec<BondSettlement>>(&args.listed_settlements)
            .map_err(|e| anyhow!("Failed to load --listed-settlements: {e:?}"))?
            .into_iter()
            .filter(|bs| bs.config_address == config_address)
            .collect();

    let transaction_executor = get_executor(rpc_client.clone(), tip_policy);

    let expired_settlements =
        get_expired_settlements(rpc_client.clone(), &config_address, &config).await?;

    close_settlements(
        &program,
        rpc_client.clone(),
        transaction_executor.clone(),
        &expired_settlements,
        &config_address,
        &fee_payer_keypair,
        &run_config,
        reporting,
    )
    .await?;

    let mapping_settlements_to_staker_authority = get_settlements(rpc_client.clone())
        .await?
        .into_iter()
        // settlement pubkey -> staker authority pubkey
        .map(|(settlement_address, _)| {
            let (settlement_staker_authority,_) = find_settlement_staker_authority(&settlement_address);
            debug!("Existing Settlement: {settlement_address}, staker authority: {settlement_staker_authority}");
            (
                settlement_address,
                settlement_staker_authority,
            )
        })
        .collect::<HashMap<Pubkey, Pubkey>>();

    reset_stake_accounts(
        &program,
        rpc_client.clone(),
        transaction_executor.clone(),
        &mapping_settlements_to_staker_authority,
        expired_settlements,
        &listed_settlements,
        &config_address,
        &config,
        &fee_payer_keypair,
        &operator_authority_keypair,
        &marinade_wallet,
        &run_config,
        reporting,
    )
    .await?;

    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn close_settlements(
    program: &Program<Arc<DynSigner>>,
    rpc_client: Arc<RpcClient>,
    transaction_executor: Arc<TransactionExecutor>,
    expired_settlements: &[(Pubkey, Settlement, Option<Bond>)],
    config_address: &Pubkey,
    fee_payer_keypair: &Arc<Keypair>,
    run_config: &RunConfig,
    reporting: &mut ReportHandler<CloseSettlementReport>,
) -> anyhow::Result<()> {
    let (bonds_withdrawer_authority, _) = find_bonds_withdrawer_authority(config_address);
    // unused by settlements without a split rent collector, so an empty or split-free batch must not fail on the lookup
    let stake_account_rent = if expired_settlements
        .iter()
        .any(|(_, settlement, _)| settlement.split_rent_collector.is_some())
    {
        fetch_stake_account_rent(rpc_client.clone())
            .await
            .map_err(CliError::retry_able)?
    } else {
        0
    };
    let stake_activation = StakeActivation::fetch(rpc_client.clone())
        .await
        .map_err(CliError::retry_able)?;
    let mut closed_settlements: Vec<(String, Pubkey, Settlement)> = vec![];
    let mut groups: Vec<Group> = vec![];
    for (settlement_address, settlement, bond) in expired_settlements.iter() {
        let (split_rent_collector, split_rent_refund_account) =
            match obtain_settlement_closing_refunds(
                rpc_client.clone(),
                settlement_address,
                settlement,
                &bonds_withdrawer_authority,
                bond.as_ref().map(|bond| &bond.vote_account),
                &stake_activation,
                stake_account_rent,
            )
            .await
            {
                Ok(SettlementRefundPubkeys {
                    split_rent_collector,
                    split_rent_refund_account,
                }) => (split_rent_collector, split_rent_refund_account),
                Err(e) => {
                    reporting.error().with_err(e).add();
                    continue;
                }
            };

        let req = program
            .request()
            .accounts(validator_bonds::accounts::CloseSettlementV2 {
                config: *config_address,
                bond: settlement.bond,
                settlement: *settlement_address,
                settlement_claims: find_settlement_claims_address(settlement_address).0,
                bonds_withdrawer_authority,
                rent_collector: settlement.rent_collector,
                split_rent_collector,
                split_rent_refund_account,
                clock: clock_sysvar_id,
                stake_program: stake_program_id,
                stake_history: stake_history_sysvar_id,
                program: validator_bonds_id,
                event_authority: find_event_authority().0,
            })
            .args(validator_bonds::instruction::CloseSettlementV2 {});
        let id = format!("close {settlement_address}");
        groups.push(group(id.clone(), req.instructions())?);
        closed_settlements.push((id, *settlement_address, settlement.clone()));
    }

    let summary = execute(
        &transaction_executor,
        &fee_payer_keypair.pubkey(),
        groups,
        &[fee_payer_keypair.clone() as Arc<dyn Signer + Send + Sync>],
        run_config,
    )
    .await;
    let landed = summary.landed();
    reporting.reportable.set_closed_settlements(
        closed_settlements
            .into_iter()
            .filter(|(id, _, _)| landed.contains(id.as_str()))
            .map(|(_, address, settlement)| (address, settlement))
            .collect(),
    );

    reporting.add_tx_execution_result(&summary, "CloseSettlements");

    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn reset_stake_accounts(
    program: &Program<Arc<DynSigner>>,
    rpc_client: Arc<RpcClient>,
    transaction_executor: Arc<TransactionExecutor>,
    mapping_settlements_to_staker_authority: &HashMap<Pubkey, Pubkey>,
    expired_settlements: Vec<(Pubkey, Settlement, Option<Bond>)>,
    listed_settlements: &[BondSettlement],
    config_address: &Pubkey,
    config: &Config,
    fee_payer_keypair: &Arc<Keypair>,
    operator_authority_keypair: &Arc<Keypair>,
    marinade_wallet: &Pubkey,
    run_config: &RunConfig,
    reporting: &mut ReportHandler<CloseSettlementReport>,
) -> anyhow::Result<()> {
    let (bonds_withdrawer_authority, _) = find_bonds_withdrawer_authority(config_address);
    // settlements that do not exist on-chain, but they were loaded from JSON files
    // we calculate mapping the settlement pubkey to the staker authority
    let non_existing_settlement_to_staker_authority = get_expired_stake_accounts(
        mapping_settlements_to_staker_authority,
        listed_settlements,
        expired_settlements,
    );
    let staker_authority_to_existing_settlements = mapping_settlements_to_staker_authority
        .iter()
        .map(|(settlement, staker_authority)| (*staker_authority, *settlement))
        .collect::<HashMap<Pubkey, Pubkey>>();
    debug!(
        "Non-existing Settlements staker authorities: {:?}",
        non_existing_settlement_to_staker_authority
            .iter()
            .map(|(k, v)| (k, v.settlement))
            .collect::<Vec<(&Pubkey, Pubkey)>>()
    );
    let stake_activation = StakeActivation::fetch(rpc_client.clone())
        .await
        .map_err(CliError::retry_able)?;
    let all_bonds_stake_accounts =
        collect_stake_accounts(rpc_client.clone(), Some(&bonds_withdrawer_authority), None)
            .await
            .map_err(CliError::retry_able)?;
    let settlement_funded_stake_accounts =
        filter_settlement_funded(all_bonds_stake_accounts, &stake_activation.clock);
    let minimal_stake_lamports =
        config.minimum_stake_lamports + STAKE_ACCOUNT_PSEUDO_RENT_EXEMPT_RESERVE;
    let mut groups: Vec<Group> = vec![];
    let mut withdraws: HashMap<String, (Pubkey, u64, u64)> = HashMap::new();
    let mut resets: HashMap<String, (Pubkey, Pubkey, u64, u64)> = HashMap::new();
    for (stake_pubkey, lamports, stake_state) in settlement_funded_stake_accounts {
        let staker_authority = if let Some(authorized) = stake_state.authorized() {
            authorized.staker
        } else {
            // this should be already filtered out, not correctly funded settlement
            continue;
        };
        // there is a stake account that belongs to a settlement that does not exist on-chain.
        //  However, we know about it as it was loaded from JSON files, these settlements are most probably
        //  those that were not created as the Bond owner did not fund the Bond account (he exited the bidding program)
        let reset_data = if let Some(reset_data) =
            non_existing_settlement_to_staker_authority.get(&staker_authority)
        {
            reset_data
        } else {
            // if the stake account does not belong to a non-existent (but known from JSON) settlement, then it has to belong to an existing settlement
            // if not then we have a dangling stake account that should be reported
            if !staker_authority_to_existing_settlements.contains_key(&staker_authority) {
                // -> not existing settlement for this stake account, and we know nothing is about (maybe for some reason the stake account was not reset in the past)
                if IGNORE_DANGLING_NOT_CLOSABLE_STAKE_ACCOUNTS_LIST
                    .contains(&stake_pubkey.to_string().as_ref())
                {
                    debug!(
                        "Stake account {stake_pubkey} is dangling but it is in the list of known problematic stake accounts, skipping it."
                    );
                } else if lamports < minimal_stake_lamports {
                    // sub-minimal dangling dust can neither be re-delegated (DelegateStake rejects
                    // below the network minimum) nor withdrawn by the current program, so it is
                    // unrecoverable here; log instead of failing the pipeline
                    info!(
                        "Stake account {stake_pubkey} is dangling and below the minimum stake size {} (balance {}); cannot be cleaned up by the pipeline, skipping.",
                        build_balance_message(minimal_stake_lamports, false, false),
                        build_balance_message(lamports, false, false),
                    );
                } else {
                    reporting.warning().with_msg(format!(
                        "Stake account {stake_pubkey} is dangling, not belonging to any Settlement. Manual intervention needed."
                    )).add();
                }
            }
            continue;
        };

        let action = reset_action(
            &stake_state,
            reset_data.vote_account.as_ref(),
            &stake_activation,
        );
        match action {
            ResetAction::Skip => {
                info!(
                    "Stake account {stake_pubkey} (settlement {}) is deactivating, locked or not delegated to the bond's vote account, skipping it",
                    reset_data.settlement
                );
            }
            ResetAction::Withdraw => {
                // Initialized non-delegated can be withdrawn by operator
                let req = program
                    .request()
                    .accounts(validator_bonds::accounts::WithdrawStake {
                        config: *config_address,
                        operator_authority: operator_authority_keypair.pubkey(),
                        settlement: reset_data.settlement,
                        stake_account: stake_pubkey,
                        bonds_withdrawer_authority,
                        withdraw_to: *marinade_wallet,
                        stake_history: stake_history_sysvar_id,
                        clock: clock_sysvar_id,
                        stake_program: stake_program_id,
                        program: validator_bonds_id,
                        event_authority: find_event_authority().0,
                    })
                    .args(validator_bonds::instruction::WithdrawStake {});
                let id = format!("withdraw {stake_pubkey}");
                groups.push(group(id.clone(), req.instructions())?);
                withdraws.insert(id, (reset_data.settlement, reset_data.epoch, lamports));
            }
            ResetAction::Reset(settlement_vote_account) => {
                let deactivated = matches!(&stake_state, StakeStateV2::Stake(_, stake, _) if stake.delegation.deactivation_epoch != u64::MAX);
                // the deployed v2.3.0 reset_stake re-delegates it and fails; remove after v2.4.0
                if deactivated && lamports < minimal_stake_lamports {
                    reporting.warning().with_msg(format!(
                        "Stake account {stake_pubkey} (settlement {}) balance {} is below the minimum stake size {}; reset skipped until the v2.4.0 program upgrade",
                        reset_data.settlement,
                        build_balance_message(lamports, false, false),
                        build_balance_message(minimal_stake_lamports, false, false),
                    )).add();
                    continue;
                }
                let req = program
                    .request()
                    .accounts(validator_bonds::accounts::ResetStake {
                        config: *config_address,
                        bond: reset_data.bond,
                        settlement: reset_data.settlement,
                        stake_account: stake_pubkey,
                        bonds_withdrawer_authority,
                        vote_account: settlement_vote_account,
                        stake_history: stake_history_sysvar_id,
                        stake_config: stake_config_id,
                        clock: clock_sysvar_id,
                        stake_program: stake_program_id,
                        program: validator_bonds_id,
                        event_authority: find_event_authority().0,
                    })
                    .args(validator_bonds::instruction::ResetStake {});
                let id = format!("reset {stake_pubkey}");
                groups.push(group(id.clone(), req.instructions())?);
                resets.insert(
                    id,
                    (
                        reset_data.settlement,
                        settlement_vote_account,
                        reset_data.epoch,
                        lamports,
                    ),
                );
            }
            ResetAction::VoteAccountLost => {
                reporting.error().with_msg(format!(
                    "To reset stake account {} (bond: {}, staker authority: {}) is required to know vote account address but that was lost. Manual intervention needed.",
                    stake_pubkey, reset_data.bond, staker_authority
                )).add();
            }
        }
    }

    let summary = execute(
        &transaction_executor,
        &fee_payer_keypair.pubkey(),
        groups,
        &[
            fee_payer_keypair.clone() as Arc<dyn Signer + Send + Sync>,
            operator_authority_keypair.clone(),
        ],
        run_config,
    )
    .await;
    for id in summary.landed() {
        if let Some((settlement, epoch, lamports)) = withdraws.get(id) {
            reporting.reportable.add_withdraw_stake(
                *settlement,
                *marinade_wallet,
                *epoch,
                *lamports,
            );
        } else if let Some((settlement, vote_account, epoch, lamports)) = resets.get(id) {
            reporting
                .reportable
                .add_reset_stake(*settlement, *vote_account, *epoch, *lamports);
        }
    }
    reporting.add_tx_execution_result(&summary, "Reset/WithdrawStakeAccounts");

    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResetAction {
    Reset(Pubkey),
    Withdraw,
    Skip,
    VoteAccountLost,
}

fn reset_action(
    stake_state: &StakeStateV2,
    vote_account: Option<&Pubkey>,
    stake_activation: &StakeActivation,
) -> ResetAction {
    match (stake_state, vote_account) {
        (StakeStateV2::Initialized(_), _) if !is_locked(stake_state, &stake_activation.clock) => {
            ResetAction::Withdraw
        }
        (StakeStateV2::Stake(..), None) => ResetAction::VoteAccountLost,
        (StakeStateV2::Stake(_, stake, _), Some(vote_account))
            if stake.delegation.deactivation_epoch == u64::MAX
                && stake.delegation.voter_pubkey == *vote_account
                && !is_locked(stake_state, &stake_activation.clock) =>
        {
            ResetAction::Reset(*vote_account)
        }
        (_, Some(vote_account))
            if settlement_source(stake_state, vote_account, stake_activation)
                == Some(SettlementSource::Deactivated) =>
        {
            ResetAction::Reset(*vote_account)
        }
        _ => ResetAction::Skip,
    }
}

async fn get_expired_settlements(
    rpc_client: Arc<RpcClient>,
    config_address: &Pubkey,
    config: &Config,
) -> Result<Vec<(Pubkey, Settlement, Option<Bond>)>, CliError> {
    let expired_settlements = load_expired_settlements(rpc_client.clone(), config_address, config)
        .await
        .map_err(CliError::retry_able)?;
    let expired_settlements_bond_pubkeys = expired_settlements
        .iter()
        .map(|(_, settlement)| settlement.bond)
        .collect::<HashSet<Pubkey>>()
        .into_iter()
        .collect::<Vec<Pubkey>>();
    let bonds = get_bonds_for_pubkeys(rpc_client, &expired_settlements_bond_pubkeys)
        .await
        .map_err(CliError::retry_able)?;
    Ok(expired_settlements
        .into_iter()
        .map(|(pubkey, settlement)| {
            let bond = bonds
                .iter()
                .find(|(bond_pubkey, _)| bond_pubkey == &settlement.bond)
                .map_or_else(|| None, |(_, bond)| bond.clone());
            (pubkey, settlement, bond)
        })
        .collect::<Vec<(Pubkey, Settlement, Option<Bond>)>>())
}

/// Verification of stake account existence that belongs to Settlements that does not exist
/// Returns: Map: staker authority -> (settlement address, bond address, bond address)
fn get_expired_stake_accounts(
    existing_settlements: &HashMap<Pubkey, Pubkey>,
    listed_settlements: &[BondSettlement],
    expired_settlements: Vec<(Pubkey, Settlement, Option<Bond>)>,
) -> HashMap<Pubkey, ResetStakeData> {
    // settlement addresses from argument -> verification what are not existing
    let not_existing_listed_settlements = listed_settlements
        .iter()
        .filter(|data| existing_settlements.get(&data.settlement_address).is_none())
        .collect::<Vec<&BondSettlement>>();
    expired_settlements
        .into_iter()
        .map(|(settlement_address, settlement, bond)| {
            let (bond_config, bond_vote_account) =
                bond.map_or_else(|| (None, None), |b| (Some(b.config), Some(b.vote_account)));
            (
                bond_config,
                settlement_address,
                settlement.epoch_created_for,
                settlement.bond,
                bond_vote_account,
            )
        })
        .chain(not_existing_listed_settlements.into_iter().map(
            |&BondSettlement {
                 config_address,
                 bond_address,
                 settlement_address,
                 vote_account_address,
                 epoch,
                 ..
             }| {
                (
                    Some(config_address),
                    settlement_address,
                    epoch,
                    bond_address,
                    Some(vote_account_address),
                )
            },
        ))
        .map(|(config, settlement, epoch, bond, vote_account)| {
            (
                find_settlement_staker_authority(&settlement).0,
                ResetStakeData {
                    _config: config,
                    vote_account,
                    bond,
                    settlement,
                    epoch,
                },
            )
        })
        // staker authority -> (settlement address, bond address, bond address)
        .collect::<HashMap<Pubkey, ResetStakeData>>()
}

struct ResetStakeData {
    _config: Option<Pubkey>,
    bond: Pubkey,
    vote_account: Option<Pubkey>,
    settlement: Pubkey,
    epoch: u64,
}

struct CloseSettlementReport {
    config: Option<Config>,
    withdraw_wallet: Pubkey,
    /// settlement pubkey, settlement account
    closed_settlements: Vec<(Pubkey, Settlement)>,
    // epoch -> settlement -> (vote account, number of stake accounts that were reset, lamports)
    reset_stake_grouped: HashMap<u64, HashMap<Pubkey, (Pubkey, u64, u64)>>,
    // epoch -> settlement -> (marinade dao wallet, number of stake accounts that were withdrawn, lamports)
    withdrawn_stake_grouped: HashMap<u64, HashMap<Pubkey, (Pubkey, u64, u64)>>,
}

impl PrintReportable for CloseSettlementReport {
    fn get_report(&self) -> Pin<Box<dyn Future<Output = Vec<String>> + '_>> {
        Box::pin(async {
            let config = if let Some(config) = &self.config {
                config
            } else {
                return vec!["No report available, not initialized yet.".to_string()];
            };
            let minimal_stake_account_lamports =
                config.minimum_stake_lamports + STAKE_ACCOUNT_PSEUDO_RENT_EXEMPT_RESERVE;

            let (reset_stake_number, reset_stake_lamports) = self.reset_stake_total();
            let (withdrawn_stake_number, withdrawn_stake_lamports) = self.withdrawn_stake_total();

            let mut report = vec![
                format!(
                    "Total number of closed settlements: {}",
                    self.closed_settlements.len(),
                ),
                format!(
                    "Number of reset stake accounts (returned to validators): {}, sum of reset SOL: {} (with rent: {})",
                    reset_stake_number,
                    build_balance_message(
                        reset_stake_lamports
                            .saturating_sub(reset_stake_number * minimal_stake_account_lamports), false, false
                    ),
                    build_balance_message(reset_stake_lamports, false, false),
                ),
                format!(
                    "Number of withdraw stake accounts (returned to Marinade DAO {}): {}, sum of withdrawn SOL: {} (with rent: {})",
                    self.withdraw_wallet,
                    withdrawn_stake_number,
                    build_balance_message(
                        withdrawn_stake_lamports
                            .saturating_sub(withdrawn_stake_number * minimal_stake_account_lamports), false, false
                    ),
                    build_balance_message(withdrawn_stake_lamports, false, false),
                ),
            ];
            let settlement_grouped_by_epoch = self
                .closed_settlements
                .iter()
                .map(|(pubkey, s)| (pubkey, s.epoch_created_for))
                .fold(HashMap::new(), |mut acc, (pubkey, epoch)| {
                    let pubkeys: &mut Vec<Pubkey> = acc.entry(epoch).or_default();
                    pubkeys.push(*pubkey);
                    acc
                });
            let mut all_epochs = settlement_grouped_by_epoch
                .keys()
                .chain(self.reset_stake_grouped.keys())
                .chain(self.withdrawn_stake_grouped.keys())
                .cloned()
                .collect::<HashSet<u64>>()
                .into_iter()
                .collect::<Vec<u64>>();
            all_epochs.sort();
            for epoch in all_epochs {
                let settlements = settlement_grouped_by_epoch
                    .get(&epoch)
                    .map_or_else(|| 0, |v| v.len());
                let reset = self
                    .reset_stake_grouped
                    .get(&epoch)
                    .map_or_else(HashMap::new, |v| v.clone());
                let withdrawn = self
                    .withdrawn_stake_grouped
                    .get(&epoch)
                    .map_or_else(HashMap::new, |v| v.clone());
                let reset_per_epoch = Self::total_number_and_lamports_single(&reset);
                let withdrawn_per_epoch = Self::total_number_and_lamports_single(&withdrawn);
                let report_string = format!(
                    "Epoch: {}, closed settlements: {}, reset stake accounts: [#{},{} SOLs], withdraw stake accounts: [#{}, {} SOLs]",
                    epoch,
                    settlements,
                    reset_per_epoch.0,
                    build_balance_message(reset_per_epoch.1, false, false),
                    withdrawn_per_epoch.0,
                    build_balance_message(withdrawn_per_epoch.1, false, false)
                );
                report.push(report_string);
                for (settlement, vote_account, num, lamports) in Self::flat_settlement_map(&reset) {
                    report.push(format!(
                        "  Reset stake account for settlement {} (vote account: {}): {}, {} SOLs",
                        settlement,
                        vote_account,
                        num,
                        build_balance_message(lamports, false, false)
                    ));
                }
                for (settlement, wallet, num, lamports) in Self::flat_settlement_map(&withdrawn) {
                    report.push(format!(
                        "  Withdraw stake account for settlement {} (wallet: {}): {}, {} SOLs",
                        settlement,
                        wallet,
                        num,
                        build_balance_message(lamports, false, false)
                    ));
                }
            }
            report
        })
    }
}

impl CloseSettlementReport {
    fn report_handler() -> ReportHandler<Self> {
        let reportable = Self {
            config: None,
            withdraw_wallet: Pubkey::default(),
            closed_settlements: vec![],
            reset_stake_grouped: HashMap::new(),
            withdrawn_stake_grouped: HashMap::new(),
        };
        ReportHandler::new(reportable)
    }

    fn init(&mut self, withdraw_wallet: Pubkey, config: &Config) {
        self.config = Some(config.clone());
        self.withdraw_wallet = withdraw_wallet;
    }

    fn set_closed_settlements(&mut self, settlements: Vec<(Pubkey, Settlement)>) {
        self.closed_settlements = settlements;
    }

    fn add_reset_stake(
        &mut self,
        settlement: Pubkey,
        vote_account: Pubkey,
        settlement_epoch: u64,
        lamports: u64,
    ) {
        let record = self
            .reset_stake_grouped
            .entry(settlement_epoch)
            .or_default();
        let data = record
            .entry(settlement)
            .or_insert((vote_account, 0_u64, 0_u64));
        *data = (data.0, data.1 + 1, data.2 + lamports);
    }

    fn add_withdraw_stake(
        &mut self,
        settlement: Pubkey,
        wallet: Pubkey,
        settlement_epoch: u64,
        lamports: u64,
    ) {
        let record = self
            .withdrawn_stake_grouped
            .entry(settlement_epoch)
            .or_default();
        let data = record.entry(settlement).or_insert((wallet, 0_u64, 0_u64));
        *data = (data.0, data.1 + 1, data.2 + lamports);
    }

    fn reset_stake_total(&self) -> (u64, u64) {
        Self::total_number_and_lamports(&self.reset_stake_grouped)
    }

    fn withdrawn_stake_total(&self) -> (u64, u64) {
        Self::total_number_and_lamports(&self.withdrawn_stake_grouped)
    }

    fn total_number_and_lamports(
        map: &HashMap<u64, HashMap<Pubkey, (Pubkey, u64, u64)>>,
    ) -> (u64, u64) {
        map.values()
            .flat_map(|v| v.values())
            .fold((0_u64, 0_u64), |acc, (_, num, lamports)| {
                (acc.0 + num, acc.1 + lamports)
            })
    }

    fn total_number_and_lamports_single(map: &HashMap<Pubkey, (Pubkey, u64, u64)>) -> (u64, u64) {
        map.values()
            .fold((0_u64, 0_u64), |acc, (_, num, lamports)| {
                (acc.0 + num, acc.1 + lamports)
            })
    }

    fn flat_settlement_map(
        map: &HashMap<Pubkey, (Pubkey, u64, u64)>,
    ) -> Vec<(Pubkey, Pubkey, u64, u64)> {
        map.iter()
            .map(|(settlement, (wallet, num, lamports))| (*settlement, *wallet, *num, *lamports))
            .collect::<Vec<(Pubkey, Pubkey, u64, u64)>>()
    }
}

#[derive(Debug, Clone, Serialize)]
struct CloseSettlementJsonSummary {
    closed_settlements: u64,
    reset_stake_accounts: u64,
    reset_stake_sol: f64,
    withdrawn_stake_accounts: u64,
    withdrawn_stake_sol: f64,
}

impl ReportSerializable for CloseSettlementReport {
    fn command_name(&self) -> &'static str {
        "close-settlement"
    }

    fn get_json_summary(&self) -> Pin<Box<dyn Future<Output = serde_json::Value> + '_>> {
        Box::pin(async {
            let lamports_to_sol = |lamports: u64| -> f64 { lamports as f64 / 1_000_000_000.0 };
            let (reset_stake_accounts, reset_stake_lamports) = self.reset_stake_total();
            let (withdrawn_stake_accounts, withdrawn_stake_lamports) = self.withdrawn_stake_total();

            let summary = CloseSettlementJsonSummary {
                closed_settlements: self.closed_settlements.len() as u64,
                reset_stake_accounts,
                reset_stake_sol: lamports_to_sol(reset_stake_lamports),
                withdrawn_stake_accounts,
                withdrawn_stake_sol: lamports_to_sol(withdrawn_stake_lamports),
            };

            serde_json::to_value(summary)
                .unwrap_or_else(|e| serde_json::json!({"error": e.to_string()}))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use solana_stake_interface::stake_flags::StakeFlags;
    use solana_stake_interface::stake_history::StakeHistory;
    use solana_stake_interface::state::{Delegation, Meta, Stake};

    const EPOCH: u64 = 1014;

    fn delegated(voter: Pubkey, deactivation_epoch: u64, lockup_epoch: u64) -> StakeStateV2 {
        let mut meta = Meta::default();
        meta.lockup.epoch = lockup_epoch;
        StakeStateV2::Stake(
            meta,
            Stake {
                delegation: Delegation {
                    voter_pubkey: voter,
                    stake: 1_000_000_000,
                    activation_epoch: EPOCH - 10,
                    deactivation_epoch,
                    ..Delegation::default()
                },
                ..Stake::default()
            },
            StakeFlags::empty(),
        )
    }

    fn action(state: &StakeStateV2, vote_account: Option<&Pubkey>) -> ResetAction {
        reset_action(
            state,
            vote_account,
            &StakeActivation {
                clock: solana_sdk::clock::Clock {
                    epoch: EPOCH,
                    ..Default::default()
                },
                stake_history: StakeHistory::default(),
                new_rate_activation_epoch: Some(EPOCH - 1),
            },
        )
    }

    #[test]
    fn reset_action_follows_the_settlement_source() {
        let vote = Pubkey::new_unique();
        assert_eq!(
            action(&StakeStateV2::Initialized(Meta::default()), None),
            ResetAction::Withdraw
        );
        assert_eq!(
            action(&delegated(vote, EPOCH - 2, 0), Some(&vote)),
            ResetAction::Reset(vote)
        );
        assert_eq!(
            action(&delegated(vote, u64::MAX, 0), Some(&vote)),
            ResetAction::Reset(vote)
        );
        assert_eq!(
            action(&delegated(vote, u64::MAX, EPOCH + 1), Some(&vote)),
            ResetAction::Skip
        );
        assert_eq!(
            action(&delegated(Pubkey::new_unique(), u64::MAX, 0), Some(&vote)),
            ResetAction::Skip
        );
        assert_eq!(
            action(&delegated(vote, EPOCH, 0), Some(&vote)),
            ResetAction::Skip
        );
        assert_eq!(
            action(&delegated(Pubkey::new_unique(), EPOCH - 2, 0), Some(&vote)),
            ResetAction::Skip
        );
        assert_eq!(
            action(&delegated(vote, EPOCH - 2, EPOCH + 1), Some(&vote)),
            ResetAction::Skip
        );
        assert_eq!(
            action(&delegated(vote, EPOCH - 2, 0), None),
            ResetAction::VoteAccountLost
        );
    }
}
