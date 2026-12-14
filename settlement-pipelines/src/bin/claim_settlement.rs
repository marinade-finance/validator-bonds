use anchor_client::{DynSigner, Program};
use anyhow::anyhow;
use clap::Parser;
use log::{debug, error, info, warn};
use serde::Serialize;
use settlement_pipelines::arguments::{
    init_from_opts, ExecutionOpts, GlobalOpts, InitializedGlobalOpts, ReportOpts, TipPolicyOpts,
};
use settlement_pipelines::executor::{execute, RunSummary};
use settlement_pipelines::init::{get_executor, init_log};
use settlement_pipelines::json_data::load_merkle_tree_collections;
use settlement_pipelines::marinade_liquid::{
    fetch_marinade_liquid_stake_list, filter_listed, MarinadeLiquidStakeList,
};
use settlement_pipelines::reporting::{
    with_reporting_ext, PrintReportable, ReportHandler, ReportSerializable,
};
use settlement_pipelines::reporting_data::{ReportingReasonSettlement, SettlementsReportData};
use settlement_pipelines::settlement_data::{parse_from_merkle_tree_collections, SettlementRecord};
use settlement_pipelines::settlements::{list_claimable_settlements, ClaimableSettlementsReturn};
use settlement_pipelines::stake_accounts::{
    plan_merges_into_largest, prepare_merge_instructions, prioritize_for_claiming,
    STAKE_ACCOUNT_PSEUDO_RENT_EXEMPT_RESERVE,
};
use settlement_pipelines::stake_accounts_cache::StakeAccountsCache;
use settlement_pipelines::FINALIZATION_WAIT_TIMEOUT;
use solana_cli_output::display::build_balance_message;
use solana_client::nonblocking::rpc_client::RpcClient;
use solana_sdk::pubkey::Pubkey;
use solana_sdk::signature::{Keypair, Signer};
use solana_sdk::sysvar::clock::ID as clock_id;
use solana_sdk_ids::sysvar::stake_history::ID as stake_history_id;
use solana_stake_interface::program::ID as stake_program_id;
use solana_transaction_builder::{group, Group};
use solana_transaction_builder_executor::{GroupOutcome, GroupStatus, RunConfig, RunReport};
use solana_transaction_executor::TransactionExecutor;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::str::FromStr;
use std::sync::Arc;
use tokio::time::sleep;
use validator_bonds::constants::MARINADE_LIQUID_STAKE_WITHDRAW_AUTHORITY;
use validator_bonds::instructions::ClaimSettlementV2Args;
use validator_bonds::state::config::find_bonds_withdrawer_authority;
use validator_bonds::state::settlement::{
    find_settlement_claims_address, find_settlement_staker_authority, Settlement,
};
use validator_bonds::ID as validator_bonds_id;
use validator_bonds_common::cli_result::{CliError, CliResult};
use validator_bonds_common::config::get_config;
use validator_bonds_common::constants::find_event_authority;
use validator_bonds_common::constants::{
    DIRECT_STAKING_EXIT_STAKE_AUTHORITY, DIRECT_STAKING_STAKE_AUTHORITY,
};
use validator_bonds_common::settlement_claims::SettlementClaimsBitmap;
use validator_bonds_common::settlements::{
    get_settlement_claims_for_settlement_pubkeys, get_settlements_for_pubkeys,
};
use validator_bonds_common::stake_accounts::{
    collect_stake_accounts, filter_settlement_sources, CollectedStakeAccounts, StakeActivation,
};

/// Re-plans of claims whose source stake account vanished before the run reports them as errors.
const MAX_CLAIM_SOURCE_RELOADS: usize = 3;

#[derive(Parser, Debug)]
#[command(author, version, about, long_about = None)]
struct Args {
    #[clap(flatten)]
    global_opts: GlobalOpts,

    /// Merkle tree collection JSON files.
    /// Each file contains a self-contained MerkleTreeCollection with all necessary data.
    #[arg(required = true, short = 'f', long, value_delimiter = ' ', num_args(1..))]
    json_files: Vec<PathBuf>,

    /// forcing epoch, overriding ones loaded from json files of settlement_json_files
    /// mostly useful for testing purposes
    #[arg(long)]
    epoch: Option<u64>,

    #[clap(flatten)]
    execution_opts: ExecutionOpts,

    #[clap(flatten)]
    tip_policy_opts: TipPolicyOpts,

    #[clap(flatten)]
    report_opts: ReportOpts,
}

#[tokio::main]
async fn main() -> CliResult {
    let args: Args = Args::parse();
    let mut reporting = ClaimSettlementsReport::report_handler();
    let result = real_main(&mut reporting, &args).await;
    with_reporting_ext::<ClaimSettlementsReport>(&mut reporting, result, &args.report_opts).await
}

async fn real_main(
    reporting: &mut ReportHandler<ClaimSettlementsReport>,
    args: &Args,
) -> anyhow::Result<()> {
    init_log(&args.global_opts);

    let InitializedGlobalOpts {
        fee_payer,
        operator_authority: _,
        run_config,
        tip_policy,
        rpc_client,
        program,
    } = init_from_opts(
        &args.global_opts,
        &args.execution_opts,
        &args.tip_policy_opts,
    )?;

    let collections = load_merkle_tree_collections(&args.json_files, args.global_opts.config)?;
    if collections.is_empty() {
        return Err(anyhow!(
            "No merkle tree collections loaded from provided files"
        ));
    }
    // a skipped file only logs; without a report entry a partially loaded run leaves claims behind and stays green
    if collections.len() != args.json_files.len() {
        reporting
            .error()
            .with_msg(format!(
                "Loaded {} of {} merkle tree files, the rest was skipped",
                collections.len(),
                args.json_files.len(),
            ))
            .add();
    }

    // Resolve config address: from CLI or from merkle tree
    let config_address = args.global_opts.config.unwrap_or_else(|| {
        let config = collections[0].validator_bonds_config;
        info!("Using config address from merkle tree: {config}");
        config
    });
    info!("Claiming settlements for validator-bonds config: {config_address}");
    let config = get_config(rpc_client.clone(), config_address)
        .await
        .map_err(CliError::retry_able)?;

    let minimal_stake_lamports =
        config.minimum_stake_lamports + STAKE_ACCOUNT_PSEUDO_RENT_EXEMPT_RESERVE;

    let json_loaded_settlements_per_epoch =
        parse_from_merkle_tree_collections(&collections, args.epoch).map_err(CliError::critical)?;

    // loaded from RPC on-chain data
    let mut claimable_settlements =
        list_claimable_settlements(rpc_client.clone(), &config_address, &config).await?;

    // Filter claimable settlements to only epochs with provided JSON merkle tree data.
    // Settlements for epochs without JSON data cannot be claimed (merkle tree nodes are required),
    // and processing them would waste merge transactions and produce spurious errors.
    let json_epochs: HashSet<u64> = json_loaded_settlements_per_epoch.keys().copied().collect();
    let before_filter_count = claimable_settlements.len();
    claimable_settlements.retain(|s| {
        let dominated_epoch = s.settlement.epoch_created_for;
        let has_json = json_epochs.contains(&dominated_epoch);
        if !has_json {
            info!(
                "Filtering out claimable settlement {} for epoch {} (no JSON merkle tree data provided for this epoch)",
                s.settlement_address, dominated_epoch
            );
        }
        has_json
    });
    if claimable_settlements.len() < before_filter_count {
        info!(
            "Filtered claimable settlements from {} to {} (limited to epochs with JSON data: {:?})",
            before_filter_count,
            claimable_settlements.len(),
            json_epochs
        );
    }

    reporting.reportable.init(
        rpc_client.clone(),
        &json_loaded_settlements_per_epoch,
        &claimable_settlements,
    );

    let transaction_executor = get_executor(rpc_client.clone(), tip_policy);

    let stake_activation = StakeActivation::fetch(rpc_client.clone())
        .await
        .map_err(CliError::retry_able)?;

    merge_stake_accounts(
        &mut claimable_settlements,
        &program,
        &config_address,
        &stake_activation,
        rpc_client.clone(),
        transaction_executor.clone(),
        &fee_payer,
        &run_config,
        reporting,
    )
    .await?;

    let mut settlement_claimed_amounts: HashMap<Pubkey, u64> = HashMap::new();
    let mut stake_accounts_to_cache = StakeAccountsCache::default();
    let mut marinade_liquid: Option<anyhow::Result<MarinadeLiquidStakeList>> = None;

    for claimable_settlement in claimable_settlements {
        let json_matching_settlement = match get_settlement_from_json(
            &json_loaded_settlements_per_epoch,
            &claimable_settlement,
        ) {
            Ok(json_record) => json_record,
            Err(e) => {
                reporting.add_cli_error(e);
                continue;
            }
        };

        info!(
            "Claiming settlement {}, vote account {}, claim amount {}, for epoch {}, number of FROM stake accounts {}, already claimed merkle tree nodes {}",
            claimable_settlement.settlement_address,
            json_matching_settlement.vote_account_address,
            build_balance_message(json_matching_settlement.max_total_claim_sum, false, false),
            claimable_settlement.settlement.epoch_created_for,
            claimable_settlement.stake_accounts.len(),
            claimable_settlement.settlement_claims.number_of_set_bits(),
        );

        claim_settlement(
            &program,
            rpc_client.clone(),
            transaction_executor.clone(),
            &fee_payer,
            claimable_settlement,
            json_matching_settlement,
            &config_address,
            &run_config,
            reporting,
            &mut settlement_claimed_amounts,
            &mut stake_accounts_to_cache,
            &mut marinade_liquid,
            minimal_stake_lamports,
            &stake_activation,
        )
        .await?;
    }

    Ok(())
}

/// process merging stake accounts (that is to be claimed) if possible
#[allow(clippy::too_many_arguments)]
async fn merge_stake_accounts(
    claimable_settlements: &mut [ClaimableSettlementsReturn],
    program: &Program<Arc<DynSigner>>,
    config_address: &Pubkey,
    stake_activation: &StakeActivation,
    rpc_client: Arc<RpcClient>,
    transaction_executor: Arc<TransactionExecutor>,
    fee_payer: &Arc<Keypair>,
    run_config: &RunConfig,
    reporting: &mut ReportHandler<ClaimSettlementsReport>,
) -> anyhow::Result<()> {
    let mut groups: Vec<Group> = vec![];
    let mut settlements_with_merge_operation: HashSet<Pubkey> = HashSet::new();
    for claimable_settlement in claimable_settlements.iter() {
        // every state group is merged into its largest account
        for (destination, destination_type, possible_to_merge) in
            plan_merges_into_largest(&claimable_settlement.stake_accounts, stake_activation)
        {
            settlements_with_merge_operation.insert(claimable_settlement.settlement_address);
            let (merge_groups, _) = prepare_merge_instructions(
                possible_to_merge,
                destination.0,
                destination.1,
                destination_type,
                &claimable_settlement.settlement_address,
                None,
                program,
                config_address,
                &find_settlement_staker_authority(&claimable_settlement.settlement_address).0,
                stake_activation,
            )
            .await?;
            groups.extend(merge_groups);
        }
    }
    let summary = execute(
        &transaction_executor,
        &fee_payer.pubkey(),
        groups,
        &[fee_payer.clone() as Arc<dyn Signer + Send + Sync>],
        run_config,
    )
    .await;
    reporting.add_tx_execution_result(&summary, "MergeSettlementStakeAccounts");
    // after execution let's consult which stake accounts were not merged
    for settlement_address in settlements_with_merge_operation {
        for s in claimable_settlements
            .iter_mut()
            .filter(|s| s.settlement_address == settlement_address)
        {
            s.stake_accounts = load_settlement_sources(
                rpc_client.clone(),
                config_address,
                &settlement_address,
                &s.vote_account,
                stake_activation,
            )
            .await?;
        }
    }
    Ok(())
}

/// Stake accounts of the settlement that can pay its claims.
async fn load_settlement_sources(
    rpc_client: Arc<RpcClient>,
    config_address: &Pubkey,
    settlement_address: &Pubkey,
    vote_account: &Pubkey,
    stake_activation: &StakeActivation,
) -> anyhow::Result<CollectedStakeAccounts> {
    let (withdrawer_authority, _) = find_bonds_withdrawer_authority(config_address);
    let (stake_authority, _) = find_settlement_staker_authority(settlement_address);
    let stake_accounts = collect_stake_accounts(
        rpc_client,
        Some(&withdrawer_authority),
        Some(&stake_authority),
    )
    .await?;
    Ok(filter_settlement_sources(
        stake_accounts,
        vote_account,
        stake_activation,
    ))
}

/// Failed claims whose source stake account vanished: (group id, tree node index, source).
fn vanished_source_claims(
    outcomes: &[GroupOutcome],
    claim_sources: &HashMap<String, (u64, Pubkey, u64)>,
    current_sources: &HashSet<Pubkey>,
) -> Vec<(String, u64, Pubkey)> {
    outcomes
        .iter()
        .filter(|outcome| {
            matches!(
                outcome.status,
                GroupStatus::Failed { .. }
                    | GroupStatus::NotSent { .. }
                    | GroupStatus::NotLanded { .. }
            )
        })
        .filter_map(|outcome| {
            claim_sources
                .get(&outcome.id)
                .filter(|(_, source, _)| !current_sources.contains(source))
                .map(|(index, source, _)| (outcome.id.clone(), *index, *source))
        })
        .collect()
}

/// Source and amount of each claim with an unknown outcome, it may still land.
fn unknown_claims(
    outcomes: &[GroupOutcome],
    claim_sources: &HashMap<String, (u64, Pubkey, u64)>,
) -> Vec<(Pubkey, u64)> {
    outcomes
        .iter()
        .filter(|outcome| matches!(outcome.status, GroupStatus::Unknown { .. }))
        .filter_map(|outcome| claim_sources.get(&outcome.id))
        .map(|(_, source, claim)| (*source, *claim))
        .collect()
}

/// Clears the reservations of the reloaded `sources` and reserves every unknown claim again.
fn reserve_after_reload<'a>(
    claimed_amounts: &mut HashMap<Pubkey, u64>,
    sources: impl Iterator<Item = &'a Pubkey>,
    unknown_claims: &[(Pubkey, u64)],
) {
    for source in sources {
        claimed_amounts.remove(source);
    }
    for (source, claim) in unknown_claims {
        *claimed_amounts.entry(*source).or_insert(0) += claim;
    }
}

fn without_groups(summary: &RunSummary, group_ids: &HashSet<&str>) -> RunSummary {
    RunSummary {
        report: RunReport {
            groups: summary
                .report
                .groups
                .iter()
                .filter(|outcome| !group_ids.contains(outcome.id.as_str()))
                .cloned()
                .collect(),
            transactions: summary.report.transactions.clone(),
        },
        tx_count: summary.tx_count,
        ix_count: summary.ix_count,
    }
}

#[allow(clippy::too_many_arguments)]
async fn claim_settlement(
    program: &Program<Arc<DynSigner>>,
    rpc_client: Arc<RpcClient>,
    transaction_executor: Arc<TransactionExecutor>,
    fee_payer: &Arc<Keypair>,
    mut claimable_settlement: ClaimableSettlementsReturn,
    settlement_json_data: &SettlementRecord,
    config_address: &Pubkey,
    run_config: &RunConfig,
    reporting: &mut ReportHandler<ClaimSettlementsReport>,
    settlement_claimed_amounts: &mut HashMap<Pubkey, u64>,
    stake_accounts_to_cache: &mut StakeAccountsCache,
    marinade_liquid: &mut Option<anyhow::Result<MarinadeLiquidStakeList>>,
    minimal_stake_lamports: u64,
    stake_activation: &StakeActivation,
) -> anyhow::Result<()> {
    // tree node indexes to claim again, the claims whose source stake account vanished
    let mut retry_indexes: Option<HashSet<u64>> = None;
    let mut source_reloads: usize = 0;
    // retry rounds plan only the vanished claims, so unknown claims of all rounds are kept here
    let mut unknown: Vec<(Pubkey, u64)> = vec![];
    loop {
        let (groups, claim_sources) = plan_claim_groups(
            program,
            rpc_client.clone(),
            &claimable_settlement,
            settlement_json_data,
            config_address,
            reporting,
            settlement_claimed_amounts,
            stake_accounts_to_cache,
            marinade_liquid,
            minimal_stake_lamports,
            stake_activation,
            retry_indexes.as_ref(),
        )
        .await?;

        let summary = execute(
            &transaction_executor,
            &fee_payer.pubkey(),
            groups,
            &[fee_payer.clone() as Arc<dyn Signer + Send + Sync>],
            run_config,
        )
        .await;
        let execution_message = format!(
            "ClaimSettlement {}",
            claimable_settlement.settlement_address
        );
        unknown.extend(unknown_claims(&summary.report.groups, &claim_sources));

        // a failed claim whose source stake account is gone is planned again from reloaded accounts
        let has_failed_claims = summary.report.groups.iter().any(|outcome| {
            matches!(
                outcome.status,
                GroupStatus::Failed { .. }
                    | GroupStatus::NotSent { .. }
                    | GroupStatus::NotLanded { .. }
            )
        });
        let vanished = if has_failed_claims {
            match load_settlement_sources(
                rpc_client.clone(),
                config_address,
                &claimable_settlement.settlement_address,
                &claimable_settlement.vote_account,
                stake_activation,
            )
            .await
            {
                Ok(reloaded) => {
                    let current_sources: HashSet<Pubkey> = reloaded.iter().map(|s| s.0).collect();
                    let vanished = vanished_source_claims(
                        &summary.report.groups,
                        &claim_sources,
                        &current_sources,
                    );
                    if !vanished.is_empty() {
                        reserve_after_reload(
                            settlement_claimed_amounts,
                            claimable_settlement
                                .stake_accounts
                                .iter()
                                .chain(reloaded.iter())
                                .map(|(pubkey, _, _)| pubkey),
                            &unknown,
                        );
                        claimable_settlement.stake_accounts = reloaded;
                    }
                    vanished
                }
                Err(e) => {
                    reporting.retryable().with_err(e).add();
                    vec![]
                }
            }
        } else {
            vec![]
        };
        if vanished.is_empty() {
            reporting.add_tx_execution_result(&summary, execution_message);
            break;
        }
        let vanished_ids: HashSet<&str> = vanished.iter().map(|(id, _, _)| id.as_str()).collect();
        reporting
            .add_tx_execution_result(&without_groups(&summary, &vanished_ids), &execution_message);
        if source_reloads >= MAX_CLAIM_SOURCE_RELOADS {
            for (_, index, source) in vanished.iter() {
                reporting.error().with_msg(format!(
                    "Claim source stake account {} of settlement {} vanished, index {} (epoch {}) not claimed after {} reloads of the settlement stake accounts",
                    source,
                    claimable_settlement.settlement_address,
                    index,
                    claimable_settlement.settlement.epoch_created_for,
                    MAX_CLAIM_SOURCE_RELOADS,
                )).add();
            }
            break;
        }
        source_reloads += 1;
        warn!(
            "Settlement {}: {} claims failed as their source stake accounts vanished, reloaded stake accounts and claiming again ({}/{})",
            claimable_settlement.settlement_address,
            vanished.len(),
            source_reloads,
            MAX_CLAIM_SOURCE_RELOADS,
        );
        retry_indexes = Some(vanished.iter().map(|(_, index, _)| *index).collect());
    }

    Ok(())
}

/// Claim groups and, by group id, each claim's (tree node index, source, amount).
#[allow(clippy::too_many_arguments)]
async fn plan_claim_groups(
    program: &Program<Arc<DynSigner>>,
    rpc_client: Arc<RpcClient>,
    claimable_settlement: &ClaimableSettlementsReturn,
    settlement_json_data: &SettlementRecord,
    config_address: &Pubkey,
    reporting: &mut ReportHandler<ClaimSettlementsReport>,
    settlement_claimed_amounts: &mut HashMap<Pubkey, u64>,
    stake_accounts_to_cache: &mut StakeAccountsCache,
    marinade_liquid: &mut Option<anyhow::Result<MarinadeLiquidStakeList>>,
    minimal_stake_lamports: u64,
    stake_activation: &StakeActivation,
    retry_indexes: Option<&HashSet<u64>>,
) -> anyhow::Result<(Vec<Group>, HashMap<String, (u64, Pubkey, u64)>)> {
    let (bonds_withdrawer_authority, _) = find_bonds_withdrawer_authority(config_address);
    let empty_stake_accounts: CollectedStakeAccounts = vec![];
    let mut groups: Vec<Group> = vec![];
    let mut claim_sources: HashMap<String, (u64, Pubkey, u64)> = HashMap::new();
    for tree_node in settlement_json_data.tree_nodes.iter() {
        assert_eq!(
            claimable_settlement.settlement_address,
            settlement_json_data.settlement_address
        );
        if retry_indexes.is_some_and(|indexes| !indexes.contains(&tree_node.index)) {
            continue;
        }
        if claimable_settlement
            .settlement_claims
            .is_set(tree_node.index)
        {
            debug!("Settlement claim {} already exists for tree node stake:{}/withdrawer:{}/claim:{}/index:{}, settlement {}",
                    claimable_settlement.settlement_address, tree_node.stake_authority, tree_node.withdraw_authority,
                    build_balance_message(tree_node.claim, false, false),
                    tree_node.index,
                    settlement_json_data.settlement_address);
            continue;
        }
        let proof = if let Some(proof) = tree_node.proof.clone() {
            proof
        } else {
            reporting.error().with_msg(format!(
                "No proof found for tree node stake:{}/withdrawer:{}/claim:{}/index:{}, settlement {}",
                tree_node.stake_authority,
                tree_node.withdraw_authority,
                build_balance_message(tree_node.claim, false, false),
                tree_node.index,
                settlement_json_data.settlement_address,
            )).add();
            continue;
        };
        if tree_node.claim == 0 {
            reporting.warning().with_msg(format!(
                "Tree node claim is zero for stake:{}/withdrawer:{}/claim:{}/index:{}, settlement {}",
                tree_node.stake_authority,
                tree_node.withdraw_authority,
                build_balance_message(tree_node.claim, false, false),
                tree_node.index,
                settlement_json_data.settlement_address,
            )).add();
            continue;
        }

        let is_liquid = tree_node.withdraw_authority == MARINADE_LIQUID_STAKE_WITHDRAW_AUTHORITY;
        if is_liquid && marinade_liquid.is_none() {
            *marinade_liquid = Some(fetch_marinade_liquid_stake_list(rpc_client.clone()).await);
        }
        let liquid = match marinade_liquid.as_ref().filter(|_| is_liquid) {
            None => None,
            Some(Ok(liquid)) => Some(liquid),
            Some(Err(e)) => {
                reporting.retryable().with_msg(format!(
                    "Cannot load the Marinade liquid stake list to claim index {} of settlement {}: {e:?}",
                    tree_node.index,
                    settlement_json_data.settlement_address,
                )).add();
                continue;
            }
        };

        let stake_account_from = {
            let stake_account_from =
                claimable_settlement
                    .stake_accounts
                    .iter()
                    .find(|(pubkey, lamports, _)| {
                        let utilized_lamports =
                            settlement_claimed_amounts.entry(*pubkey).or_insert(0);
                        if lamports
                            .saturating_sub(*utilized_lamports)
                            .saturating_sub(minimal_stake_lamports)
                            >= tree_node.claim
                        {
                            settlement_claimed_amounts
                                .entry(*pubkey)
                                .and_modify(|e| *e += tree_node.claim);
                            true
                        } else {
                            false
                        }
                    });
            if let Some((pubkey, _, _)) = stake_account_from {
                *pubkey
            } else {
                reporting.warning().with_msg(format!(
                    "No stake account found with enough SOLs to claim {} from, settlement {}, index: {}, epoch {}",
                    build_balance_message(tree_node.claim, false, false),
                    settlement_json_data.settlement_address,
                    tree_node.index,
                    claimable_settlement.settlement.epoch_created_for
                )).add();
                reporting
                    .reportable
                    .update_no_account_from(settlement_json_data, tree_node.claim);
                continue;
            }
        };

        let stake_accounts_to = stake_accounts_to_cache
            .get(
                rpc_client.clone(),
                &tree_node.withdraw_authority,
                &tree_node.stake_authority,
            )
            .await
            .unwrap_or_else(|e| {
                reporting.retryable().with_err(e).add();
                &empty_stake_accounts
            });
        let listed_stake_accounts_to;
        let stake_accounts_to = if let Some(liquid) = liquid {
            listed_stake_accounts_to = filter_listed(stake_accounts_to, &liquid.stake_accounts);
            &listed_stake_accounts_to
        } else {
            stake_accounts_to
        };
        let stake_account_to = prioritize_for_claiming(
            stake_accounts_to,
            stake_activation,
        ).map_or_else(|e| {
            reporting.warning().with_msg(format!(
                "No available stake account found where to claim into of staker/withdraw authorities {}/{}{} (epoch: {}, settlement: {}, claim: {}, index: {}): {:?}",
                tree_node.stake_authority, tree_node.withdraw_authority,
                if is_liquid { " listed in the Marinade liquid stake list" } else { "" },
                settlement_json_data.epoch,
                settlement_json_data.settlement_address,
                tree_node.claim,
                tree_node.index,
                e
            )).add();
            None
        }, Some);
        let stake_account_to: Pubkey = if let Some(stake_account_to) = stake_account_to {
            stake_account_to
        } else {
            // stake accounts for these authorities were not found in this or some prior run (error was already reported)
            reporting.reportable.update_no_account_to(
                settlement_json_data,
                tree_node.claim,
                &tree_node.stake_authority,
            );
            continue;
        };

        let req = program
            .request()
            .accounts(validator_bonds::accounts::ClaimSettlementV2 {
                config: *config_address,
                bond: settlement_json_data.bond_address,
                settlement: settlement_json_data.settlement_address,
                settlement_claims: claimable_settlement.settlement_claims_address,
                stake_account_from,
                stake_account_to,
                bonds_withdrawer_authority,
                stake_history: stake_history_id,
                stake_program: stake_program_id,
                marinade_liquid_state: liquid.map(|liquid| liquid.state),
                marinade_liquid_stake_list: liquid.map(|liquid| liquid.stake_list),
                program: validator_bonds_id,
                clock: clock_id,
                event_authority: find_event_authority().0,
            })
            .args(validator_bonds::instruction::ClaimSettlementV2 {
                claim_settlement_args: ClaimSettlementV2Args {
                    proof,
                    stake_account_staker: tree_node.stake_authority,
                    stake_account_withdrawer: tree_node.withdraw_authority,
                    claim: tree_node.claim,
                    index: tree_node.index,
                    tree_node_hash: tree_node.hash().to_bytes(),
                },
            });
        let group_id = format!(
            "claim {} {}",
            settlement_json_data.settlement_address, tree_node.index
        );
        claim_sources.insert(
            group_id.clone(),
            (tree_node.index, stake_account_from, tree_node.claim),
        );
        groups.push(group(group_id, req.instructions())?);
    }
    Ok((groups, claim_sources))
}

fn get_settlement_from_json<'a>(
    per_epoch_settlement_records: &'a HashMap<u64, Vec<SettlementRecord>>,
    on_chain_settlement: &ClaimableSettlementsReturn,
) -> Result<&'a SettlementRecord, CliError> {
    let settlement_epoch = on_chain_settlement.settlement.epoch_created_for;
    let settlement_merkle_tree = if let Some(settlement_merkle_tree) =
        per_epoch_settlement_records.get(&settlement_epoch)
    {
        settlement_merkle_tree
    } else {
        return Err(CliError::Critical(anyhow!(
                "No JSON merkle tree data found for settlement {} epoch {}, probably missing JSON input data for epoch (e.g., bidding/rewards or protected-events data)",
                on_chain_settlement.settlement_address,
                settlement_epoch
            )));
    };

    // find on-chain data match with json data
    let matching_settlement = settlement_merkle_tree.iter().find(|settlement_from_json| {
        settlement_from_json.settlement_address == on_chain_settlement.settlement_address
    });
    let matching_settlement = if let Some(settlement) = matching_settlement {
        settlement
    } else {
        return Err(CliError::Critical(anyhow!(
            "No matching JSON merkle-tree data has been found for on-chain settlement {}, bond {} in epoch {}",
            on_chain_settlement.settlement_address,
            on_chain_settlement.settlement.bond,
            settlement_epoch
        )));
    };

    if on_chain_settlement.settlement.max_total_claim != matching_settlement.max_total_claim_sum
        || on_chain_settlement.settlement.merkle_root != matching_settlement.merkle_root
    {
        return Err(CliError::Critical(anyhow!(
            "Mismatch between on-chain settlement and JSON data for settlement {}, bond {} in epoch {}",
            on_chain_settlement.settlement_address,
            on_chain_settlement.settlement.bond,
            settlement_epoch
        )));
    }
    if on_chain_settlement.stake_accounts.is_empty() {
        return Err(CliError::Critical(anyhow!(
            "No stake accounts found on-chain for settlement {}",
            on_chain_settlement.settlement_address
        )));
    }
    Ok(matching_settlement)
}

struct ClaimSettlementsReport {
    rpc_client: Option<Arc<RpcClient>>,
    settlements_per_epoch: HashMap<u64, ClaimSettlementReport>,
}

#[derive(Default, Debug)]
struct AlreadyClaimed {
    number_of_set_bits: u64,
    lamports_claimed: u64,
    lamports_funded: u64,
    max_total_claim: u64,
    max_merkle_nodes: u64,
}

impl AlreadyClaimed {
    fn claimed(&self) -> (u64, u64) {
        (self.number_of_set_bits, self.lamports_claimed)
    }

    fn total(&self) -> (u64, u64) {
        (self.max_merkle_nodes, self.max_total_claim)
    }
}

fn is_direct_staking_authority(stake_authority: &Pubkey) -> bool {
    [
        DIRECT_STAKING_STAKE_AUTHORITY,
        DIRECT_STAKING_EXIT_STAKE_AUTHORITY,
    ]
    .iter()
    .any(|authority| {
        Pubkey::from_str(authority).expect("hardcoded direct staking authority is a valid pubkey")
            == *stake_authority
    })
}

#[derive(Default)]
struct ClaimSettlementReport {
    json_loaded_settlements: HashSet<SettlementRecord>,
    // settlement pubkey -> (number of claimed merkle tree nodes, amount claimed)
    already_claimed: HashMap<Pubkey, AlreadyClaimed>,
    // reason why claiming was not possible with amounts
    settlements_claimable_no_account_to: HashMap<Pubkey, u64>,
    settlements_claimable_no_account_from: HashMap<Pubkey, u64>,
    // direct-staking leaves lost to a missing destination; the user may have revoked the staker
    // authority or withdrawn, which is accepted but must stay measurable
    direct_staking_no_account_to: u64,
}

impl ClaimSettlementsReport {
    fn report_handler() -> ReportHandler<Self> {
        let claim_settlement_report = Self {
            rpc_client: None,
            settlements_per_epoch: HashMap::new(),
        };
        ReportHandler::new(claim_settlement_report)
    }

    fn init(
        &mut self,
        rpc_client: Arc<RpcClient>,
        json_loaded_data: &HashMap<u64, Vec<SettlementRecord>>,
        claimable_settlements: &[ClaimableSettlementsReturn],
    ) {
        info!(
            "Number of claimable settlements: {} [{}]; JSON data: [{}]",
            claimable_settlements.len(),
            claimable_settlements
                .iter()
                .fold(HashMap::new(), |mut acc, item| {
                    *acc.entry(item.settlement.epoch_created_for).or_insert(0) += 1;
                    acc
                })
                .iter()
                .map(|(epoch, count)| format!("{epoch}: {count}"))
                .collect::<Vec<_>>()
                .join(", "),
            json_loaded_data
                .iter()
                .map(|(k, v)| format!("epoch {}: {}", k, v.len()))
                .collect::<Vec<_>>()
                .join(", ")
        );
        self.rpc_client = Some(rpc_client);
        for claimable_settlement in claimable_settlements {
            let report = self.mut_ref(claimable_settlement.settlement.epoch_created_for);
            // we expect the claimable settlement is not loaded as multiple items from chain
            if let Some(already_claimed) = report
                .already_claimed
                .get(&claimable_settlement.settlement_address)
            {
                error!(
                    "Claimable settlement {} already loaded ({:?}, new: ({:?}, {})), skipping",
                    claimable_settlement.settlement_address,
                    already_claimed,
                    claimable_settlement.settlement,
                    claimable_settlement.settlement_claims.number_of_set_bits()
                );
                continue;
            } else {
                report.already_claimed.insert(
                    claimable_settlement.settlement_address,
                    AlreadyClaimed {
                        number_of_set_bits: claimable_settlement
                            .settlement_claims
                            .number_of_set_bits(),
                        lamports_claimed: claimable_settlement.settlement.lamports_claimed,
                        lamports_funded: claimable_settlement.settlement.lamports_funded,
                        max_total_claim: claimable_settlement.settlement.max_total_claim,
                        max_merkle_nodes: claimable_settlement.settlement.max_merkle_nodes,
                    },
                );
                report
                    .settlements_claimable_no_account_to
                    .insert(claimable_settlement.settlement_address, 0_u64);
                report
                    .settlements_claimable_no_account_from
                    .insert(claimable_settlement.settlement_address, 0_u64);
            }
        }
        for (epoch, record) in json_loaded_data {
            let report = self.mut_ref(*epoch);
            report
                .json_loaded_settlements
                .extend(record.iter().cloned());
        }
    }

    /// issue of no stake account to claim from, adding to report
    fn update_no_account_from(
        &mut self,
        settlement_record: &SettlementRecord,
        tree_node_claim: u64,
    ) {
        let report = self.mut_ref(settlement_record.epoch);
        Self::update_no_account(
            &mut report.settlements_claimable_no_account_from,
            &settlement_record.settlement_address,
            tree_node_claim,
        );
    }

    /// issue of no stake account to claim to, adding to report
    fn update_no_account_to(
        &mut self,
        settlement_record: &SettlementRecord,
        tree_node_claim: u64,
        stake_authority: &Pubkey,
    ) {
        let report = self.mut_ref(settlement_record.epoch);
        Self::update_no_account(
            &mut report.settlements_claimable_no_account_to,
            &settlement_record.settlement_address,
            tree_node_claim,
        );
        if is_direct_staking_authority(stake_authority) {
            report.direct_staking_no_account_to += 1;
        }
    }

    fn update_no_account(
        map: &mut HashMap<Pubkey, u64>,
        settlement_address: &Pubkey,
        tree_node_claim: u64,
    ) {
        map.entry(*settlement_address)
            .and_modify(|no_account| *no_account += tree_node_claim)
            .or_insert_with(|| tree_node_claim);
    }

    fn mut_ref(&mut self, epoch: u64) -> &mut ClaimSettlementReport {
        self.settlements_per_epoch.entry(epoch).or_default()
    }

    /// returns settlements from chain, mapping: settlement pubkey -> (Settlement, SettlementClaimsBitmap)
    async fn load_settlements_from_chain(
        &self,
    ) -> anyhow::Result<HashMap<Pubkey, Option<(Settlement, SettlementClaimsBitmap)>>> {
        let rpc_client = if let Some(rpc_client) = &self.rpc_client {
            rpc_client
        } else {
            return Err(anyhow!("No report available, not initialized yet."));
        };

        let settlements_at_init = self
            .settlements_per_epoch
            .values()
            .flat_map(|report| report.already_claimed.keys())
            .cloned()
            .collect::<Vec<Pubkey>>();

        // Vec <Settlement pubkey, Settlement data>
        let settlements =
            get_settlements_for_pubkeys(rpc_client.clone(), &settlements_at_init).await;
        // Vec <Settlement pubkey, Settlement Claim pubkey, Settlement Claim data>
        let settlement_claims =
            get_settlement_claims_for_settlement_pubkeys(rpc_client.clone(), &settlements_at_init)
                .await;

        let mut settlements_map: HashMap<Pubkey, Option<(Settlement, SettlementClaimsBitmap)>> =
            HashMap::new();

        match (settlements, settlement_claims) {
            (Ok(settlements), Ok(settlement_claims)) => {
                let mut settlement_claims_map = settlement_claims
                    .into_iter()
                    .map(|(settlement_pubkey, _, claim)| (settlement_pubkey, claim))
                    .collect::<HashMap<_, _>>();
                for (pubkey, settlement) in settlements {
                    let settlement_claims_data = settlement_claims_map.remove(&pubkey);
                    let settlement_data = if let (Some(settlement), Some(Some(settlement_claims))) =
                        (settlement, settlement_claims_data)
                    {
                        Some((settlement, settlement_claims))
                    } else {
                        let settlement_claims_pubkey = find_settlement_claims_address(&pubkey).0;
                        debug!(
                            "[Reporting] Data for Settlement accounts {pubkey}/{settlement_claims_pubkey} not found on-chain"
                        );
                        None
                    };
                    settlements_map.insert(pubkey, settlement_data);
                }
            }
            (e1, e2) => {
                return Err(anyhow!(
                    "Error load settlement claiming: settlements: {e1:?}, claims: {e2:?}"
                ));
            }
        };

        Ok(settlements_map)
    }
}

impl ClaimSettlementReport {
    /// returns sum of already claimed (merkle tree nodes, amount claimed)
    fn sum_already_claimed(&self) -> AlreadyClaimed {
        self.already_claimed
            .values()
            .fold(AlreadyClaimed::default(), |acc, claimed| AlreadyClaimed {
                number_of_set_bits: acc.number_of_set_bits + claimed.number_of_set_bits,
                lamports_claimed: acc.lamports_claimed + claimed.lamports_claimed,
                lamports_funded: acc.lamports_funded + claimed.lamports_funded,
                max_total_claim: acc.max_total_claim + claimed.max_total_claim,
                max_merkle_nodes: acc.max_merkle_nodes + claimed.max_merkle_nodes,
            })
    }

    /// (sum merkle nodes, sum lamports)
    fn sum_json_loaded_settlements(&self) -> (u64, u64) {
        self.json_loaded_settlements
            .iter()
            .fold((0, 0), |(nodes, lamports), next| {
                (
                    nodes + next.max_total_claim,
                    lamports + next.max_total_claim_sum,
                )
            })
    }

    fn sum_claimed(values: &HashMap<Pubkey, (u64, u64)>) -> (u64, u64) {
        values.values().fold((0, 0), |acc, (nodes, lamports)| {
            (acc.0 + nodes, acc.1 + lamports)
        })
    }

    /// (settlements number, nodes, lamports) by reason
    fn sum_by_reason(
        &self,
        nodes_and_amounts: &HashMap<Pubkey, (u64, u64)>,
    ) -> HashMap<ReportingReasonSettlement, (u64, u64, u64)> {
        let settlement_pubkeys = nodes_and_amounts.keys().cloned().collect::<Vec<_>>();
        let by_reason = SettlementsReportData::group_by_reason(
            &self.json_loaded_settlements,
            &settlement_pubkeys,
        );

        by_reason
            .into_iter()
            .map(|(reason, settlement_pubkeys)| {
                let (settlements_count, claimed_nodes, claimed_lamports) = settlement_pubkeys
                    .iter()
                    .map(|pubkey| {
                        nodes_and_amounts
                            .get(pubkey)
                            .map_or_else(|| (0, 0, 0), |(nodes, lamports)| (1, *nodes, *lamports))
                    })
                    .fold((0, 0, 0), |acc, (settlements, nodes, lamports)| {
                        (acc.0 + settlements, acc.1 + nodes, acc.2 + lamports)
                    });
                (reason, (settlements_count, claimed_nodes, claimed_lamports))
            })
            .collect()
    }

    /// returns sum of no stake account to claim (to, from)
    fn sum_update_no_account(&self) -> (u64, u64) {
        let sum_no_account_to = self.settlements_claimable_no_account_to.values().sum();
        let sum_no_account_from = self.settlements_claimable_no_account_from.values().sum();
        (sum_no_account_to, sum_no_account_from)
    }

    /// The info from epoch contains the list of settlements loaded from JSON files
    /// and the list of settlements that are already claimed on-chain.
    /// This method merges the lists and returns the list of pubkeys from both sources.
    fn all_known_settlement_pubkeys(&self) -> HashSet<Pubkey> {
        self.json_loaded_settlements
            .iter()
            .map(|settlement| settlement.settlement_address)
            .chain(self.already_claimed.keys().cloned())
            .collect()
    }
}

impl PrintReportable for ClaimSettlementsReport {
    fn get_report(&self) -> Pin<Box<dyn Future<Output = Vec<String>> + '_>> {
        Box::pin(async {
            sleep(FINALIZATION_WAIT_TIMEOUT).await; // waiting for data finalization on-chain
            let after_settlements = match self.load_settlements_from_chain().await {
                Ok(value) => value,
                Err(e) => return vec![format!("Error reporting settlement claiming: {:?}", e)],
            };

            let mut report: Vec<String> = vec![];

            for (epoch, settlements_report) in &self.settlements_per_epoch {
                let AlreadyClaimed {
                    number_of_set_bits: already_claimed_nodes,
                    lamports_claimed: already_claimed_lamports,
                    lamports_funded: already_funded_lamports,
                    max_total_claim: total_claim_amount,
                    max_merkle_nodes: total_claim_nodes,
                    ..
                } = settlements_report.sum_already_claimed();
                let (json_loaded_nodes, json_loaded_lamports) =
                    settlements_report.sum_json_loaded_settlements();
                let (no_account_to, no_account_from) = settlements_report.sum_update_no_account();
                let after_amounts = after_settlements
                    .iter()
                    .map(|(settlement_pubkey, settlement)| {
                        settlement.as_ref().map_or_else(
                            || (*settlement_pubkey, (0, 0, 0)),
                            |(s, c)| {
                                if s.epoch_created_for == *epoch {
                                    (
                                        *settlement_pubkey,
                                        (1, c.number_of_set_bits(), s.lamports_claimed),
                                    )
                                } else {
                                    (*settlement_pubkey, (0, 0, 0))
                                }
                            },
                        )
                    })
                    .collect::<HashMap<_, (u64, u64, u64)>>();
                let after_settlements_count = after_amounts.iter().filter(|(_, v)| v.0 > 0).count();
                let after_amounts = after_amounts
                    .iter()
                    .map(|(p, v)| (*p, (v.1, v.2)))
                    .collect::<HashMap<_, _>>();
                let (after_claimed_nodes, after_claimed_lamports) =
                    ClaimSettlementReport::sum_claimed(&after_amounts);
                let (now_claimed_nodes, now_claimed_lamports) = (
                    after_claimed_nodes.saturating_sub(already_claimed_nodes),
                    after_claimed_lamports.saturating_sub(already_claimed_lamports),
                );

                report.push(format!(
                    "Epoch {}, on-chain claimable settlements {}, this time claimed {}/{} merkle nodes in amount of {}/{} SOLs [loaded JSON {}, {}] (not claimed reason: no target {}, no source: {})",
                    epoch,
                    after_settlements_count,
                    now_claimed_nodes,
                    total_claim_nodes,
                    build_balance_message(now_claimed_lamports, false, false),
                    build_balance_message(total_claim_amount, false, false),
                    json_loaded_nodes,
                    build_balance_message(json_loaded_lamports, false, true),
                    build_balance_message(no_account_to, false, false),
                    build_balance_message(no_account_from, false, false),
                    ));
                if settlements_report.direct_staking_no_account_to > 0 {
                    report.push(format!(
                        "  Direct staking leaves with no destination stake account: {}",
                        settlements_report.direct_staking_no_account_to
                    ));
                }
                if total_claim_nodes != json_loaded_nodes {
                    report.push(format!(
                        "  [WARNING] JSON Merkle nodes {json_loaded_nodes} do not match the Merkle nodes available on-chain {total_claim_nodes}"
                    ));
                }
                report.push(format!(
                    "  - before this already claimed {}/{} merkle nodes with {}/{} SOLs, funded {}",
                    already_claimed_nodes,
                    total_claim_nodes,
                    build_balance_message(already_claimed_lamports, false, false),
                    build_balance_message(total_claim_amount, false, false),
                    build_balance_message(already_funded_lamports, false, true),
                ));

                let already_by_reason = settlements_report.sum_by_reason(
                    &settlements_report
                        .already_claimed
                        .iter()
                        .map(|(p, i)| (*p, i.claimed()))
                        .collect(),
                );
                let total_by_reason = settlements_report.sum_by_reason(
                    &settlements_report
                        .already_claimed
                        .iter()
                        .map(|(p, i)| (*p, i.total()))
                        .collect(),
                );
                let after_by_reason = settlements_report.sum_by_reason(&after_amounts);
                for reason in ReportingReasonSettlement::items() {
                    let (_, already_reason_nodes, already_reason_lamports) =
                        already_by_reason.get(&reason).copied().unwrap_or((0, 0, 0));
                    let (_, total_reason_nodes, total_reason_lamports) =
                        total_by_reason.get(&reason).copied().unwrap_or((0, 0, 0));
                    let (after_reason_settlements, after_reason_nodes, after_reason_lamports) =
                        after_by_reason.get(&reason).copied().unwrap_or((0, 0, 0));
                    if after_reason_settlements > 0 {
                        report.push(format!(
                            "  Reason {} settlements {} with {}/{} merkle nodes in amount of {}/{} SOLs (before already claimed {}/{} nodes, {}/{} SOLs)",
                            reason,
                            after_reason_settlements,
                            after_reason_nodes.saturating_sub(already_reason_nodes),
                            total_reason_nodes,
                            build_balance_message(after_reason_lamports.saturating_sub(already_reason_lamports), false, false),
                            build_balance_message(total_reason_lamports, false, false),
                            already_reason_nodes,
                            total_reason_nodes,
                            build_balance_message(already_reason_lamports, false, false),
                            build_balance_message(total_reason_lamports, false, false),
                        ));
                    } else {
                        report.push(format!(
                            "  Reason {reason}, UNKNOWN state (JSON data not provided)"
                        ));
                    }
                }

                // for debugging purposes to list settlements with issue to be loaded from chain
                let all_known_settlement_pubkeys =
                    settlements_report.all_known_settlement_pubkeys();
                let after_settlements_keys =
                    after_settlements.keys().cloned().collect::<HashSet<_>>();
                let settlements_not_found_for_epoch = all_known_settlement_pubkeys
                    .difference(&after_settlements_keys)
                    .collect::<Vec<_>>();
                if !settlements_not_found_for_epoch.is_empty() {
                    debug!(
                        "  Epoch {epoch}, settlements loaded at start from JSON/on-chain but not found during reporting: {settlements_not_found_for_epoch:?}"
                    );
                }

                // for debugging purposes list per settlement
                for (settlement_pubkey, settlement_data) in &settlements_report.already_claimed {
                    let AlreadyClaimed {
                        number_of_set_bits: before_nodes,
                        lamports_claimed: before_lamports,
                        max_merkle_nodes: total_nodes,
                        max_total_claim: total_lamports,
                        ..
                    } = settlement_data;
                    let (now_nodes, now_lamports) = if let Some((after_nodes, after_lamports)) =
                        after_amounts.get(settlement_pubkey)
                    {
                        (
                            after_nodes.saturating_sub(*before_nodes).to_string(),
                            build_balance_message(
                                after_lamports.saturating_sub(*before_lamports),
                                false,
                                false,
                            )
                            .to_string(),
                        )
                    } else {
                        ("UNKNOWN".to_string(), "UNKNOWN".to_string())
                    };

                    debug!(
                        "Now settlement {} claimed merkle nodes {}/{}, {}/{} SOLs (not claimed reason: no target {}, no source: {})",
                        settlement_pubkey,
                        now_nodes,
                        total_nodes,
                        now_lamports,
                        build_balance_message(*total_lamports, false, false),
                        build_balance_message(*settlements_report.settlements_claimable_no_account_to.get(settlement_pubkey).unwrap_or(&0), false, false),
                        build_balance_message(*settlements_report.settlements_claimable_no_account_from.get(settlement_pubkey).unwrap_or(&0), false, false),
                    );
                    debug!(
                        "  before this already claimed {}/{} settlements with {}/{} SOLs",
                        before_nodes,
                        total_nodes,
                        build_balance_message(*before_lamports, false, false),
                        build_balance_message(*total_lamports, false, false),
                    );
                }
            }

            report
        })
    }
}

#[derive(Debug, Clone, Serialize)]
struct ClaimSettlementJsonSummary {
    epochs: Vec<EpochClaimSummary>,
}

#[derive(Debug, Clone, Serialize)]
struct EpochClaimSummary {
    epoch: u64,
    claimable_settlements: u64,
    claimed_nodes: u64,
    total_nodes: u64,
    claimed_amount_sol: f64,
    total_amount_sol: f64,
    not_claimed_no_target_sol: f64,
    not_claimed_no_source_sol: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    json_nodes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    json_amount_sol: Option<f64>,
    reasons: Vec<ReasonClaimSummary>,
}

#[derive(Debug, Clone, Serialize)]
struct ReasonClaimSummary {
    reason: String,
    settlements: u64,
    claimed_nodes: u64,
    total_nodes: u64,
    claimed_amount_sol: f64,
    total_amount_sol: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    json_nodes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    json_amount_sol: Option<f64>,
}

impl ReportSerializable for ClaimSettlementsReport {
    fn command_name(&self) -> &'static str {
        "claim-settlement"
    }

    fn get_json_summary(&self) -> Pin<Box<dyn Future<Output = serde_json::Value> + '_>> {
        Box::pin(async {
            let lamports_to_sol = |lamports: u64| -> f64 { lamports as f64 / 1_000_000_000.0 };

            // Wait for finalization and load current state from chain (same as get_report)
            sleep(FINALIZATION_WAIT_TIMEOUT).await;
            let after_settlements = match self.load_settlements_from_chain().await {
                Ok(value) => value,
                Err(e) => {
                    return serde_json::json!({"error": format!("Failed to load settlements: {}", e)})
                }
            };

            let mut sorted_epochs: Vec<_> = self.settlements_per_epoch.iter().collect();
            sorted_epochs.sort_by_key(|(epoch, _)| *epoch);

            let epochs: Vec<EpochClaimSummary> = sorted_epochs
                .iter()
                .map(|(epoch, settlements_report)| {
                    let sum_initial = settlements_report.sum_already_claimed();
                    let (json_loaded_nodes, json_loaded_lamports) =
                        settlements_report.sum_json_loaded_settlements();
                    let (no_account_to, no_account_from) =
                        settlements_report.sum_update_no_account();

                    // Build after amounts from chain data (current state after claiming)
                    let after_amounts: HashMap<Pubkey, (u64, u64)> = after_settlements
                        .iter()
                        .filter_map(|(settlement_pubkey, settlement)| {
                            settlement.as_ref().and_then(|(s, c)| {
                                if s.epoch_created_for == **epoch {
                                    Some((
                                        *settlement_pubkey,
                                        (c.number_of_set_bits(), s.lamports_claimed),
                                    ))
                                } else {
                                    None
                                }
                            })
                        })
                        .collect();

                    let claimable_settlements = after_amounts
                        .iter()
                        .filter(|(_, v)| v.0 > 0 || v.1 > 0)
                        .count() as u64;
                    let claimable_settlements = if claimable_settlements > 0 {
                        claimable_settlements
                    } else {
                        settlements_report.already_claimed.len() as u64
                    };

                    // Sum the current claimed state from chain
                    let (after_claimed_nodes, after_claimed_lamports) =
                        ClaimSettlementReport::sum_claimed(&after_amounts);

                    let total_by_reason = settlements_report.sum_by_reason(
                        &settlements_report
                            .already_claimed
                            .iter()
                            .map(|(pk, c)| (*pk, (c.max_merkle_nodes, c.max_total_claim)))
                            .collect(),
                    );

                    let after_by_reason = settlements_report.sum_by_reason(&after_amounts);

                    // Build per-reason breakdown with current chain state
                    let reasons: Vec<ReasonClaimSummary> = ReportingReasonSettlement::items()
                        .into_iter()
                        .filter_map(|reason| {
                            let (settlements, total_nodes, total_lamports) =
                                total_by_reason.get(&reason).copied().unwrap_or((0, 0, 0));
                            let (_, claimed_nodes, claimed_lamports) =
                                after_by_reason.get(&reason).copied().unwrap_or((0, 0, 0));

                            // Skip reasons with no settlements
                            if settlements == 0 {
                                return None;
                            }

                            Some(ReasonClaimSummary {
                                reason: reason.to_string(),
                                settlements,
                                claimed_nodes,
                                total_nodes,
                                claimed_amount_sol: lamports_to_sol(claimed_lamports),
                                total_amount_sol: lamports_to_sol(total_lamports),
                                json_nodes: None,
                                json_amount_sol: None,
                            })
                        })
                        .collect();

                    EpochClaimSummary {
                        epoch: **epoch,
                        claimable_settlements,
                        claimed_nodes: after_claimed_nodes,
                        total_nodes: sum_initial.max_merkle_nodes,
                        claimed_amount_sol: lamports_to_sol(after_claimed_lamports),
                        total_amount_sol: lamports_to_sol(sum_initial.max_total_claim),
                        not_claimed_no_target_sol: lamports_to_sol(no_account_to),
                        not_claimed_no_source_sol: lamports_to_sol(no_account_from),
                        json_nodes: if json_loaded_nodes > 0 {
                            Some(json_loaded_nodes)
                        } else {
                            None
                        },
                        json_amount_sol: if json_loaded_lamports > 0 {
                            Some(lamports_to_sol(json_loaded_lamports))
                        } else {
                            None
                        },
                        reasons,
                    }
                })
                .collect();

            let summary = ClaimSettlementJsonSummary { epochs };

            serde_json::to_value(summary)
                .unwrap_or_else(|e| serde_json::json!({"error": e.to_string()}))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use solana_sdk::signature::Signature;

    fn outcome(id: &str, status: GroupStatus) -> GroupOutcome {
        GroupOutcome {
            id: id.to_string(),
            status,
        }
    }

    fn failed() -> GroupStatus {
        GroupStatus::Failed {
            error: "AccountNotFound".to_string(),
            logs: vec![],
            signature: None,
        }
    }

    #[test]
    fn vanished_source_claims_are_failed_claims_whose_source_is_gone() {
        let (gone, kept) = (Pubkey::new_unique(), Pubkey::new_unique());
        let claim_sources: HashMap<String, (u64, Pubkey, u64)> = HashMap::from([
            ("landed".to_string(), (0, gone, 1)),
            ("failed-gone".to_string(), (1, gone, 1)),
            ("failed-kept".to_string(), (2, kept, 1)),
            ("not-sent-gone".to_string(), (3, gone, 1)),
            ("not-landed-gone".to_string(), (4, gone, 1)),
            ("unknown-gone".to_string(), (5, gone, 1)),
        ]);
        let outcomes = vec![
            outcome(
                "landed",
                GroupStatus::Landed {
                    signature: Signature::default(),
                    slot: 1,
                },
            ),
            outcome("failed-gone", failed()),
            outcome("failed-kept", failed()),
            outcome(
                "not-sent-gone",
                GroupStatus::NotSent {
                    reason: "simulation failed".to_string(),
                },
            ),
            outcome("not-landed-gone", GroupStatus::NotLanded { attempts: 3 }),
            // may still land, claiming it again could fail as already claimed
            outcome(
                "unknown-gone",
                GroupStatus::Unknown {
                    reason: "timeout".to_string(),
                    signatures: vec![],
                },
            ),
        ];

        let mut vanished =
            vanished_source_claims(&outcomes, &claim_sources, &HashSet::from([kept]));
        vanished.sort();

        assert_eq!(
            vanished,
            vec![
                ("failed-gone".to_string(), 1, gone),
                ("not-landed-gone".to_string(), 4, gone),
                ("not-sent-gone".to_string(), 3, gone),
            ]
        );
    }

    #[test]
    fn without_groups_drops_only_the_given_outcomes() {
        let summary = RunSummary {
            report: RunReport {
                groups: vec![outcome("a", failed()), outcome("b", failed())],
                transactions: vec![],
            },
            tx_count: 2,
            ix_count: 2,
        };

        let filtered = without_groups(&summary, &HashSet::from(["a"]));

        assert_eq!(filtered.errors().len(), 1);
        assert!(filtered.errors()[0].starts_with("b: "));
        assert_eq!(filtered.tx_count, 2);
    }

    #[test]
    fn reload_reserves_only_unknown_outcomes() {
        let (source, other) = (Pubkey::new_unique(), Pubkey::new_unique());
        let claim_sources: HashMap<String, (u64, Pubkey, u64)> = HashMap::from([
            ("unknown-1".to_string(), (0, source, 8)),
            ("unknown-2".to_string(), (1, source, 3)),
            ("failed".to_string(), (2, source, 100)),
            ("landed".to_string(), (3, other, 100)),
        ]);
        let unknown = || GroupStatus::Unknown {
            reason: "timeout".to_string(),
            signatures: vec![],
        };
        let outcomes = vec![
            outcome("unknown-1", unknown()),
            outcome("unknown-2", unknown()),
            outcome("failed", failed()),
            outcome(
                "landed",
                GroupStatus::Landed {
                    signature: Signature::default(),
                    slot: 1,
                },
            ),
        ];
        let mut claimed_amounts: HashMap<Pubkey, u64> = HashMap::new();

        reserve_after_reload(
            &mut claimed_amounts,
            [source, other].iter(),
            &unknown_claims(&outcomes, &claim_sources),
        );

        assert_eq!(claimed_amounts, HashMap::from([(source, 11)]));
    }

    // a retry round plans only the vanished claims, its reload must keep earlier unknown claims
    #[test]
    fn unknown_claim_of_an_earlier_round_stays_reserved_after_a_later_reload() {
        let (s1, s2, s3) = (
            Pubkey::new_unique(),
            Pubkey::new_unique(),
            Pubkey::new_unique(),
        );
        let unknown_status = || GroupStatus::Unknown {
            reason: "timeout".to_string(),
            signatures: vec![],
        };
        let mut claimed_amounts: HashMap<Pubkey, u64> = HashMap::new();
        let mut unknown: Vec<(Pubkey, u64)> = vec![];

        // round 1: claim A on s1 is unknown, claim B on s2 failed as s2 vanished
        let round_1_sources: HashMap<String, (u64, Pubkey, u64)> =
            HashMap::from([("A".to_string(), (0, s1, 7)), ("B".to_string(), (1, s2, 5))]);
        unknown.extend(unknown_claims(
            &[outcome("A", unknown_status()), outcome("B", failed())],
            &round_1_sources,
        ));
        reserve_after_reload(&mut claimed_amounts, [s1, s2].iter(), &unknown);
        assert_eq!(claimed_amounts, HashMap::from([(s1, 7)]));

        // round 2 plans only B, now on s3, which vanishes again: A is not in this round's outcomes
        *claimed_amounts.entry(s3).or_insert(0) += 5;
        let round_2_sources: HashMap<String, (u64, Pubkey, u64)> =
            HashMap::from([("B".to_string(), (1, s3, 5))]);
        unknown.extend(unknown_claims(&[outcome("B", failed())], &round_2_sources));
        reserve_after_reload(&mut claimed_amounts, [s1, s3].iter(), &unknown);

        assert_eq!(claimed_amounts, HashMap::from([(s1, 7)]));
    }
}
