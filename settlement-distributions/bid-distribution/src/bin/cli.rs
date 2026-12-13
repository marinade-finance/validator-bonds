use bid_distribution::apy_api::fetch_ssr_pmpe;
use bid_distribution::generators::bidding::log_floored_commissions;
use bid_distribution::generators::fee_optimizer::{
    calculate_bid_settlement_totals, generate_bid_settlements, BisectMode,
};
use bid_distribution::generators::psr_events::{
    calculate_total_psr_staker_claims, generate_psr_settlements,
};
use bid_distribution::generators::sam_penalties::{
    calculate_total_penalties, generate_penalty_settlements,
};
use bid_distribution::rewards::{
    check_rewards_dir, has_sam_configs, has_vat_unadmitted_config, load_rewards_from_directory,
    load_vat_debits, marinade_staked_vote_accounts, unpaid_vote_accounts,
};
use bid_distribution::sam_meta::{SamAuctionResult, ValidatorSamMeta};
use bid_distribution::settlement_config::BidDistributionConfig;
use bid_distribution::stake_ownership::without_foreign_liquid_stake;
use env_logger::{Builder, Env};
use rust_decimal::Decimal;
use settlement_common::leader_schedule::load_leader_slot_counts;
use settlement_common::protected_events::{
    applied_commission_bps, generate_protected_event_collection,
    DEFAULT_MAX_VAT_UNADMITTED_STAKE_BPS,
};
use settlement_common::revenue_expectation_meta::RevenueExpectationMetaCollection;
use settlement_common::settlement_collection::SettlementCollection;
use settlement_common::stake_meta_index::StakeMetaIndex;
use settlement_common::utils::{
    file_error, read_from_json_file, read_from_yaml_file, write_to_json_file,
};
use snapshot_parser::stake_meta::StakeMetaCollection;
use snapshot_parser_validator_cli::inflation_rewards_points::AlpenglowEpochType;
use snapshot_parser_validator_cli::validator_meta::ValidatorMetaCollection;
use solana_sdk::native_token::LAMPORTS_PER_SOL;
use solana_sdk::pubkey::Pubkey;
use std::collections::HashSet;
use std::path::PathBuf;
use {
    clap::Parser,
    log::{error, info, warn},
};

// prepare-bid-distribution.yml soft-fails on it; clap usage errors exit 2, anyhow 1, panics 101
const SKIPPED_VALIDATORS_EXIT_CODE: i32 = 3;

#[derive(Parser, Debug)]
#[command(
    author,
    version,
    about = "Unified bid distribution CLI for generating SAM and PSR settlements"
)]
struct Args {
    // ===== Required inputs =====
    /// Input collection data referring to stake accounts from the snapshot
    #[arg(long, env)]
    stake_meta_collection: String,

    /// Settlement configuration file (YAML)
    #[arg(long, env)]
    settlement_config: String,

    // ===== SAM-specific inputs (optional) =====
    /// SAM scoring meta collection JSON file (scoring-API `/scores/sam` shape)
    #[arg(long, env)]
    sam_meta_collection: Option<String>,

    /// ds-sam auction `results.json` (reads `auctionData.validators`); alternative to --sam-meta-collection
    #[arg(long, env)]
    sam_results_collection: Option<String>,

    /// Directory containing reward JSON files
    #[arg(long, env)]
    rewards_dir: Option<PathBuf>,

    // ===== PSR-specific inputs (optional) =====
    /// Validator meta collection JSON file (for PSR)
    #[arg(long, env)]
    validator_meta_collection: Option<String>,

    /// Validator meta collection JSON of the previous epoch (for PSR in Alpenglow epochs)
    #[arg(long, env)]
    past_validator_meta_collection: Option<String>,

    /// Revenue expectation collection JSON file (for PSR)
    #[arg(long, env)]
    revenue_expectation_collection: Option<String>,

    /// Leader schedule JSON file of the snapshot parser (for PSR in Alpenglow epochs)
    #[arg(long, env)]
    leader_schedule: Option<PathBuf>,

    /// VAT debits JSON of stakes-etl, rewards_validators_inflation_vat.json (for the VatUnadmitted PSR)
    #[arg(long, env)]
    vat_debits: Option<PathBuf>,

    /// Max stake share (bps) of VAT-unadmitted validators; raise it for a real refusal wave
    #[arg(long, env, default_value_t = DEFAULT_MAX_VAT_UNADMITTED_STAKE_BPS)]
    max_vat_unadmitted_stake_bps: u64,

    // ===== Outputs =====
    /// Output path for combined settlement collection JSON
    #[arg(long, env)]
    output_settlement_collection: String,

    /// Output path for protected events collection JSON (PSR only)
    #[arg(long, env)]
    output_protected_event_collection: Option<String>,

    /// Base URL of the apy-api service (used to fetch SSI/SSR pmpe for the scoring epoch)
    #[arg(long, env, default_value = "https://apy.marinade.finance")]
    apy_api_url: String,
}

fn main() -> anyhow::Result<()> {
    Builder::from_env(Env::default().default_filter_or("info")).init();

    info!("Starting unified bid distribution...");
    let args: Args = Args::parse();

    // Load settlement configuration
    info!(
        "Loading settlement configuration: {:?}",
        args.settlement_config
    );
    let bid_distribution_config: BidDistributionConfig =
        read_from_yaml_file(&args.settlement_config)
            .map_err(file_error("settlement-config", &args.settlement_config))?;
    bid_distribution_config.fee_config.validate()?;

    info!(
        "Whitelist stake authorities: {:?}",
        bid_distribution_config.whitelist_stake_authorities
    );

    // Load stake meta collection (always required)
    info!("Loading stake meta collection...");
    let stake_meta_collection: StakeMetaCollection =
        read_from_json_file(&args.stake_meta_collection).map_err(file_error(
            "stake-meta-collection",
            &args.stake_meta_collection,
        ))?;

    // settlements pay only stake that is Marinade's, rewards are still read for all stake accounts
    let (settlement_stake_meta_collection, foreign_liquid_stake) =
        without_foreign_liquid_stake(&stake_meta_collection);
    if !foreign_liquid_stake.is_empty() {
        warn!(
            "Left out {} stake accounts with the Marinade liquid staker authority but another withdraw authority: {:?}",
            foreign_liquid_stake.len(),
            foreign_liquid_stake
        );
    }

    info!("Building stake meta collection index...");
    let stake_meta_index = StakeMetaIndex::new(&settlement_stake_meta_collection);
    let stake_meta_epoch = stake_meta_collection.epoch;

    let stake_authority_filter = bid_distribution_config.whitelist_stake_authorities_filter();
    let exiting_stake_authority_filter = bid_distribution_config.exiting_stake_authorities_filter();

    let validator_meta_collection: Option<ValidatorMetaCollection> = match &args
        .validator_meta_collection
    {
        Some(path) => {
            info!("Loading validator meta collection...");
            Some(read_from_json_file(path).map_err(file_error("validator-meta-collection", path))?)
        }
        None => None,
    };

    check_rewards_dir(&bid_distribution_config, args.rewards_dir.is_some())?;
    let rewards_collection = match &args.rewards_dir {
        Some(rewards_dir) => {
            info!("Loading rewards from directory: {rewards_dir:?}");
            let mut rewards_collection =
                load_rewards_from_directory(rewards_dir, &stake_meta_collection)?;
            let rewards_epoch = rewards_collection.epoch;
            anyhow::ensure!(
                rewards_epoch == stake_meta_epoch,
                "Epoch mismatch between rewards collection ({rewards_epoch}) and stake meta collection ({stake_meta_epoch})",
            );
            let applied_bps = validator_meta_collection
                .iter()
                .flat_map(|c| &c.validator_metas)
                .map(|m| (m.vote_account, applied_commission_bps(m)))
                .collect();
            rewards_collection.set_applied_inflation_commission(&applied_bps);
            info!(
                "Loaded rewards for {} vote accounts, total rewards: {}",
                rewards_collection.rewards_by_vote_account.len(),
                rewards_collection.total_rewards()
            );
            Some(rewards_collection)
        }
        None => None,
    };

    let mut all_settlements = vec![];
    let mut adj_max_fee_bps: Option<u64> = None;
    let mut adj_min_fee_bps: Option<u64> = None;
    let mut collection_ssr_pmpe: Option<f64> = None;
    let mut skipped_validators = vec![];
    let mut skipped_charges = vec![];

    // ===== PSR Settlements (Protected Events) =====
    let psr_configs = bid_distribution_config.psr_settlements();
    let mut total_staker_psr_settlements = Decimal::ZERO;

    if !psr_configs.is_empty() {
        info!("Generating PSR settlements...");

        let validator_meta_collection = validator_meta_collection.ok_or_else(|| {
            anyhow::anyhow!(
                "--validator-meta-collection is required when PSR settlement configs are present"
            )
        })?;
        let revenue_path = args.revenue_expectation_collection.as_ref().ok_or_else(|| {
            anyhow::anyhow!("--revenue-expectation-collection is required when PSR settlement configs are present")
        })?;

        info!("Loading revenue expectation meta collection...");
        let revenue_expectation_meta_collection: RevenueExpectationMetaCollection =
            read_from_json_file(revenue_path)
                .map_err(file_error("revenue-expectation-collection", revenue_path))?;

        let leader_slots = match &args.leader_schedule {
            Some(path)
                if validator_meta_collection.alpenglow_epoch_type
                    == Some(AlpenglowEpochType::Alpenglow) =>
            {
                info!("Loading leader schedule {path:?}...");
                Some(load_leader_slot_counts(
                    path,
                    validator_meta_collection.epoch,
                )?)
            }
            Some(path) => {
                info!("Not an Alpenglow epoch, leader schedule {path:?} is not used");
                None
            }
            None => None,
        };
        let unpaid = if has_vat_unadmitted_config(&bid_distribution_config) {
            let rewards_collection = rewards_collection
                .as_ref()
                .expect("check_rewards_dir requires --rewards-dir for VatUnadmittedSettlement");
            Some(unpaid_vote_accounts(
                &stake_meta_collection,
                rewards_collection,
            ))
        } else {
            None
        };
        let vat_debited = args
            .vat_debits
            .as_deref()
            .map(|path| load_vat_debits(path, validator_meta_collection.epoch))
            .transpose()?;
        let previously_staked = match &args.past_validator_meta_collection {
            Some(path) => {
                let past: ValidatorMetaCollection = read_from_json_file(path)
                    .map_err(file_error("past-validator-meta-collection", path))?;
                anyhow::ensure!(
                    past.epoch + 1 == validator_meta_collection.epoch,
                    "--past-validator-meta-collection is of epoch {}, expected {}",
                    past.epoch,
                    validator_meta_collection.epoch - 1
                );
                Some(
                    past.validator_metas
                        .iter()
                        .filter(|meta| meta.stake > 0)
                        .map(|meta| meta.vote_account)
                        .collect::<HashSet<_>>(),
                )
            }
            None => None,
        };

        info!("Generating protected event collection...");
        let protected_event_collection = generate_protected_event_collection(
            validator_meta_collection,
            revenue_expectation_meta_collection,
            leader_slots.as_ref(),
            previously_staked.as_ref(),
            unpaid.as_ref(),
            vat_debited.as_ref(),
            &marinade_staked_vote_accounts(
                &settlement_stake_meta_collection,
                &*stake_authority_filter,
            ),
            args.max_vat_unadmitted_stake_bps,
        )?;

        // Output protected events if requested
        if let Some(output_path) = &args.output_protected_event_collection {
            info!("Writing protected events collection to {output_path}");
            write_to_json_file(&protected_event_collection, output_path)
                .map_err(file_error("output-protected-event-collection", output_path))?;
        }

        info!("Generating PSR settlements...");
        let (psr_settlements, psr_skipped) = generate_psr_settlements(
            &stake_meta_index,
            &protected_event_collection,
            &stake_authority_filter,
            &psr_configs,
        )?;
        skipped_charges.extend(psr_skipped);
        info!("Generated {} PSR settlements", psr_settlements.len());
        total_staker_psr_settlements = calculate_total_psr_staker_claims(&psr_settlements);
        all_settlements.extend(psr_settlements);
    } else {
        // No PSR configs — fail if PSR inputs were partially provided (likely a mistake)
        anyhow::ensure!(
            args.validator_meta_collection.is_none()
                && args.past_validator_meta_collection.is_none()
                && args.revenue_expectation_collection.is_none()
                && args.vat_debits.is_none(),
            "PSR inputs (--validator-meta-collection, --past-validator-meta-collection, --revenue-expectation-collection, --vat-debits) provided but no PSR settlement configs found in config file"
        );
    }

    // ===== SAM Settlements (Bidding + Penalties) =====
    if has_sam_configs(&bid_distribution_config) {
        info!("Generating SAM settlements...");

        let rewards_collection = rewards_collection.as_ref().ok_or_else(|| {
            anyhow::anyhow!("--rewards-dir is required when SAM settlement configs are present")
        })?;
        let bidding_config = bid_distribution_config.bidding_config().ok_or_else(|| {
            anyhow::anyhow!("Bidding settlement config is required in bid-distribution-config")
        })?;
        let bid_too_low_penalty_config = bid_distribution_config
            .bid_too_low_penalty_config()
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "BidTooLowPenalty settlement config is required in bid-distribution-config"
                )
            })?;
        let blacklist_penalty_config = bid_distribution_config
            .blacklist_penalty_config()
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "BlacklistPenalty settlement config is required in bid-distribution-config"
                )
            })?;
        let bond_risk_fee_config =
            bid_distribution_config
                .bond_risk_fee_config()
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "BondRiskFee settlement config is required in bid-distribution-config"
                    )
                })?;

        let sam_validator_metas: Vec<ValidatorSamMeta> =
            match (&args.sam_meta_collection, &args.sam_results_collection) {
                (Some(_), Some(_)) => anyhow::bail!(
                    "Provide only one of --sam-meta-collection or --sam-results-collection"
                ),
                (Some(path), None) => {
                    info!("Loading SAM scoring meta collection (scores/sam shape): {path}");
                    read_from_json_file(path).map_err(file_error("sam-meta-collection", path))?
                }
                (None, Some(path)) => {
                    info!("Loading SAM auction results collection (results.json): {path}");
                    let results: SamAuctionResult = read_from_json_file(path)
                        .map_err(file_error("sam-results-collection", path))?;
                    results.into_validator_sam_metas()
                }
                (None, None) => anyhow::bail!(
                    "--sam-meta-collection or --sam-results-collection is required when SAM settlement configs are present"
                ),
            };
        anyhow::ensure!(
            !sam_validator_metas.is_empty(),
            "SAM settlement configs are present but the SAM input contains no validators"
        );
        // Each meta drives a full settlement-claim set over the validator's staker stake,
        // so a duplicate vote account would double that validator's claims. Upstream
        // (ds-sam) emits one row per vote account; fail loudly if that ever breaks.
        let mut seen_votes = HashSet::with_capacity(sam_validator_metas.len());
        let duplicate_votes: Vec<_> = sam_validator_metas
            .iter()
            .filter(|m| !seen_votes.insert(m.vote_account))
            .map(|m| m.vote_account)
            .collect();
        anyhow::ensure!(
            duplicate_votes.is_empty(),
            "SAM input contains duplicate vote accounts: {duplicate_votes:?}"
        );

        let bisect_mode = if bid_distribution_config.fee_config.min_sol_revenue.is_some() {
            BisectMode::TargetSolRevenue
        } else {
            BisectMode::TargetStakerPmpe
        };

        // Epoch consistency verification
        let metas_epochs: HashSet<u64> = sam_validator_metas
            .iter()
            .map(|meta| meta.epoch as u64)
            .collect();
        anyhow::ensure!(
            metas_epochs.iter().all(|v| *v == stake_meta_epoch),
            "Epoch mismatch between SAM metas ({metas_epochs:?}) and stake meta collection ({stake_meta_epoch})",
        );
        log_floored_commissions(&sam_validator_metas);

        // Generate penalty settlements first — total_staker_penalties is needed for target_pmpe derivation.
        info!("Generating penalty settlements...");
        let (penalty_settlements, penalty_skipped) = generate_penalty_settlements(
            &stake_meta_index,
            &sam_validator_metas,
            bid_too_low_penalty_config,
            blacklist_penalty_config,
            bond_risk_fee_config,
            &bid_distribution_config.fee_config,
            &*stake_authority_filter,
        )?;
        skipped_charges.extend(penalty_skipped);
        info!(
            "Generated {} penalty settlements",
            penalty_settlements.len()
        );
        let total_staker_penalties = calculate_total_penalties(&penalty_settlements);
        all_settlements.extend(penalty_settlements);

        let total_staker_extras = total_staker_penalties + total_staker_psr_settlements;
        let target_pmpe = if let Some(rev) = bid_distribution_config.fee_config.min_sol_revenue {
            let target_sol_lamports = rev * Decimal::from(LAMPORTS_PER_SOL);
            // Probe at target_pmpe=0 (always feasible) to read fee-independent totals.
            // Rewards and stake are unaffected by fee level — this gives us settlement_sol
            // and total_stake needed to derive the equivalent target_pmpe for the real bisection.
            let probe = generate_bid_settlements(
                &stake_meta_index,
                &sam_validator_metas,
                rewards_collection,
                bidding_config,
                &bid_distribution_config.fee_config,
                &*stake_authority_filter,
                &*exiting_stake_authority_filter,
                Some(Decimal::ZERO),
                total_staker_extras,
                BisectMode::TargetStakerPmpe,
            )?;
            let probe_totals = calculate_bid_settlement_totals(&probe.settlements);
            let (settlement_sol, total_stake) = (probe_totals.rewards, probe_totals.stake);
            let pmpe = if total_stake.is_zero() {
                Decimal::ZERO
            } else {
                ((settlement_sol + total_staker_extras - target_sol_lamports) / total_stake)
                    .clamp(Decimal::ZERO, Decimal::ONE)
                    * Decimal::ONE_THOUSAND
            };
            info!("{bisect_mode:?}: settlement_sol={settlement_sol} target_sol={target_sol_lamports} target_pmpe={pmpe}");
            Some(pmpe)
        } else {
            let ssr = fetch_ssr_pmpe(&args.apy_api_url, stake_meta_epoch)?;
            info!("SSI/SSR: {ssr} pmpe (epoch {stake_meta_epoch})");
            collection_ssr_pmpe = Some(f64::try_from(ssr).unwrap_or(0.0));
            bid_distribution_config
                .fee_config
                .min_yield_premium_over_ssr_pmpe
                .map(|x| ssr + x)
        };
        info!("target_pmpe: {target_pmpe:?}");

        // Generate bid settlements
        info!("Generating bid settlements...");
        let bid = generate_bid_settlements(
            &stake_meta_index,
            &sam_validator_metas,
            rewards_collection,
            bidding_config,
            &bid_distribution_config.fee_config,
            &*stake_authority_filter,
            &*exiting_stake_authority_filter,
            target_pmpe,
            total_staker_extras,
            bisect_mode,
        )?;
        info!("Generated {} bid settlements", bid.settlements.len());
        adj_max_fee_bps = Some(bid.adj_max_fee_bps);
        adj_min_fee_bps = Some(bid.adj_min_fee_bps);
        skipped_validators.extend(bid.skipped_validators);
        all_settlements.extend(bid.settlements);
    } else {
        // No SAM configs — fail if SAM inputs were partially provided (likely a mistake)
        anyhow::ensure!(
            args.sam_meta_collection.is_none() && args.sam_results_collection.is_none(),
            "SAM inputs (--sam-meta-collection, --sam-results-collection) provided but no SAM settlement configs found in config file"
        );
    }

    // Sort settlements deterministically by reason and vote account
    all_settlements.sort_by_key(|s| (s.reason.to_string(), s.vote_account));

    // Create settlement collection
    let settlement_collection = SettlementCollection {
        slot: stake_meta_collection.slot,
        epoch: stake_meta_collection.epoch,
        settlements: all_settlements,
        adj_max_fee_bps,
        adj_min_fee_bps,
        ssr_pmpe: collection_ssr_pmpe,
    };

    info!(
        "Total settlements generated: {}",
        settlement_collection.settlements.len()
    );

    // Write outputs
    info!(
        "Writing settlement collection to {}",
        args.output_settlement_collection
    );
    ensure_no_skipped_charges(&skipped_charges)?;
    write_to_json_file(&settlement_collection, &args.output_settlement_collection).map_err(
        file_error(
            "output-settlement-collection",
            &args.output_settlement_collection,
        ),
    )?;

    if !skipped_validators.is_empty() {
        for (vote_account, err) in &skipped_validators {
            error!("Skipped validator {vote_account}: settlement computation failed: {err}");
        }
        error!(
            "Settlement computation failed for {} validator(s), output written without them",
            skipped_validators.len()
        );
        std::process::exit(SKIPPED_VALIDATORS_EXIT_CODE);
    }
    info!("Finished.");
    Ok(())
}

/// PSR and penalty totals price every validator's bid fee, so a partial set must not be written.
fn ensure_no_skipped_charges(skipped_charges: &[(Pubkey, String)]) -> anyhow::Result<()> {
    for (vote_account, err) in skipped_charges {
        error!("Skipped validator {vote_account}: settlement computation failed: {err}");
    }
    anyhow::ensure!(
        skipped_charges.is_empty(),
        "PSR or penalty settlement computation failed for {} validator(s), settlement collection not written",
        skipped_charges.len()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_skipped_psr_or_penalty_validator_fails_the_run() {
        assert!(ensure_no_skipped_charges(&[]).is_ok());
        let err =
            ensure_no_skipped_charges(&[(Pubkey::new_unique(), "u64".to_string())]).unwrap_err();
        assert!(err.to_string().contains("1 validator(s)"), "{err}");
    }
}
