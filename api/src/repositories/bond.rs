use super::common::{pg_transient, postgres_connect, read_yaml_input, CommonStoreOptions};
use crate::dto::SqlSerializableBondType;

use rust_decimal::Decimal;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use tokio_postgres::{types::ToSql, Client};
use validator_bonds_common::cli_result::CliError;
use validator_bonds_common::dto::{BondType, ValidatorBondRecord};

/// ds-sam-calc relay from bonds-eventing: per-validator calc blobs (keyed by vote
/// account) + the per-epoch meta. Untyped — the CLI's ds-sam-calc owns the shape.
#[derive(Default)]
pub struct AuctionContext {
    pub meta: Option<Value>,
    pub validators: HashMap<String, Value>,
}

pub async fn get_auction_context(
    psql_client: &Client,
    bond_type: BondType,
) -> anyhow::Result<AuctionContext> {
    let sql_bond_type: SqlSerializableBondType = bond_type.into();

    // One statement → one snapshot: meta and the per-validator blobs can't come from two
    // different auctions, and validators are pinned to the meta epoch so a partially-saved
    // (failed-event) validator's stale-epoch blob is excluded from the reconstructed result.
    let rows = psql_client
        .query(
            "SELECT
               (SELECT data FROM bond_event_meta WHERE bond_type = $1) AS meta,
               (SELECT json_object_agg(vote_account, auction_validator)
                  FROM bond_event_state
                  WHERE bond_type = $1
                    AND auction_validator IS NOT NULL
                    AND epoch = (SELECT epoch FROM bond_event_meta WHERE bond_type = $1)
               ) AS validators",
            &[&sql_bond_type],
        )
        .await?;

    let Some(row) = rows.first() else {
        return Ok(AuctionContext::default());
    };

    let meta = row.get::<_, Option<Value>>("meta");
    let validators = match row.get::<_, Option<Value>>("validators") {
        Some(Value::Object(map)) => map.into_iter().collect(),
        _ => HashMap::new(),
    };

    Ok(AuctionContext { meta, validators })
}

pub async fn get_bonds_by_type(
    psql_client: &Client,
    bond_type: BondType,
) -> anyhow::Result<Vec<ValidatorBondRecord>> {
    get_bonds_query(psql_client, Some(bond_type.into())).await
}

pub async fn get_bonds(psql_client: &Client) -> anyhow::Result<Vec<ValidatorBondRecord>> {
    get_bonds_query(psql_client, None).await
}

async fn get_bonds_query(
    psql_client: &Client,
    bond_type: Option<SqlSerializableBondType>,
) -> anyhow::Result<Vec<ValidatorBondRecord>> {
    let base_query = "
        SELECT *
        FROM bonds
        WHERE epoch = (
            SELECT MAX(epoch)
            FROM bonds
            WHERE 1=1
            {bond_type_filter}
        )
        {bond_type_filter}
    ";

    let (query_string, params): (String, Vec<&(dyn ToSql + Sync)>) = match bond_type {
        Some(ref bt) => {
            let query = base_query.replace("{bond_type_filter}", "AND bond_type = $1");
            (query, vec![bt])
        }
        None => {
            let query = base_query.replace("{bond_type_filter}", "");
            (query, vec![])
        }
    };

    let rows = psql_client.query(&query_string, &params).await?;
    rows.into_iter().map(map_bond_row).collect()
}

/// Both configs at one epoch. `/v1/validators/protected` sums their collateral, and each type is
/// stored by its own pipeline run, so a per-type `MAX(epoch)` could sum two different epochs.
pub async fn get_summable_bonds(psql_client: &Client) -> anyhow::Result<Vec<ValidatorBondRecord>> {
    let bidding: SqlSerializableBondType = BondType::Bidding.into();
    let institutional: SqlSerializableBondType = BondType::Institutional.into();

    let rows = psql_client
        .query(
            "SELECT *
             FROM bonds
             WHERE bond_type IN ($1, $2)
               AND epoch = (
                   SELECT MIN(newest) FROM (
                       SELECT MAX(epoch) AS newest
                       FROM bonds
                       WHERE bond_type IN ($1, $2)
                       GROUP BY bond_type
                   ) newest_per_type
               )",
            &[&bidding, &institutional],
        )
        .await?;
    rows.into_iter().map(map_bond_row).collect()
}

fn map_bond_row(row: tokio_postgres::Row) -> anyhow::Result<ValidatorBondRecord> {
    let bond_type: SqlSerializableBondType = row.get("bond_type");
    Ok(ValidatorBondRecord {
        pubkey: row.get("pubkey"),
        vote_account: row.get("vote_account"),
        authority: row.get("authority"),
        epoch: row.get::<_, i32>("epoch").try_into()?,
        cpmpe: row.get::<_, Decimal>("cpmpe"),
        max_stake_wanted: row.get::<_, Decimal>("max_stake_wanted"),
        updated_at: row.get("updated_at"),
        funded_amount: row.get::<_, Decimal>("funded_amount"),
        effective_amount: row.get::<_, Decimal>("effective_amount"),
        fundable_amount: row.get::<_, Option<Decimal>>("fundable_amount"),
        remaining_witdraw_request_amount: row.get::<_, Decimal>("remaining_witdraw_request_amount"),
        remainining_settlement_claim_amount: row
            .get::<_, Decimal>("remainining_settlement_claim_amount"),
        bond_type: bond_type.into(),
        inflation_commission_bps: row.get("inflation_commission_bps"),
        mev_commission_bps: row.get("mev_commission_bps"),
        block_commission_bps: row.get("block_commission_bps"),
    })
}

#[derive(Debug, Clone, PartialEq)]
pub struct BondTotals {
    pub count: u64,
    pub funded_amount: Decimal,
}

fn collection_totals(bonds: &[ValidatorBondRecord]) -> anyhow::Result<(BondType, i32, BondTotals)> {
    let Some(first) = bonds.first() else {
        anyhow::bail!("No bonds to store");
    };
    anyhow::ensure!(
        bonds
            .iter()
            .all(|bond| bond.bond_type.as_str() == first.bond_type.as_str()),
        "Bonds span multiple bond types, expected only {}",
        first.bond_type.as_str()
    );
    anyhow::ensure!(
        bonds.iter().all(|bond| bond.epoch == first.epoch),
        "Bonds span multiple epochs, expected only {}",
        first.epoch
    );
    let mut pubkeys = HashSet::new();
    if let Some(duplicate) = bonds.iter().find(|bond| !pubkeys.insert(&bond.pubkey)) {
        anyhow::bail!("Bond {} appears more than once", duplicate.pubkey);
    }
    Ok((
        first.bond_type.clone(),
        i32::try_from(first.epoch)?,
        BondTotals {
            count: bonds.len() as u64,
            funded_amount: bonds.iter().map(|bond| bond.funded_amount).sum(),
        },
    ))
}

/// A drop below a tenth of the latest stored collection is a broken collection, not real bond churn.
fn collapse_reason(previous: &BondTotals, incoming: &BondTotals) -> Option<String> {
    if previous.count > 0 && incoming.count * 10 < previous.count {
        return Some(format!(
            "bond count dropped from {} to {}",
            previous.count, incoming.count
        ));
    }
    if previous.funded_amount > Decimal::ZERO
        && incoming.funded_amount * Decimal::TEN < previous.funded_amount
    {
        return Some(format!(
            "funded amount dropped from {} to {}",
            previous.funded_amount, incoming.funded_amount
        ));
    }
    None
}

pub async fn latest_bond_totals(
    psql_client: &Client,
    bond_type: BondType,
) -> anyhow::Result<BondTotals> {
    let sql_bond_type: SqlSerializableBondType = bond_type.into();
    let row = psql_client
        .query_one(
            "SELECT COUNT(*) AS count, COALESCE(SUM(funded_amount), 0) AS funded_amount
               FROM bonds
              WHERE bond_type = $1
                AND epoch = (SELECT MAX(epoch) FROM bonds WHERE bond_type = $1)",
            &[&sql_bond_type],
        )
        .await?;
    Ok(BondTotals {
        count: row.get::<_, i64>("count").try_into()?,
        funded_amount: row.get("funded_amount"),
    })
}

pub async fn store_bonds(options: CommonStoreOptions) -> anyhow::Result<()> {
    const CHUNK_SIZE: usize = 512;
    const PARAMS_PER_INSERT: usize = 16;

    let bonds: Vec<ValidatorBondRecord> = read_yaml_input(&options.input_path)?;
    let (bond_type, epoch, incoming) = collection_totals(&bonds).map_err(CliError::critical)?;

    let mut psql_client = postgres_connect(&options).await?;

    let previous = latest_bond_totals(&psql_client, bond_type.clone())
        .await
        .map_err(CliError::retry_able)?;
    if let Some(reason) = collapse_reason(&previous, &incoming) {
        return Err(CliError::critical(anyhow::anyhow!(
            "Refusing to store {} bonds of epoch {epoch}: {reason}",
            bond_type.as_str()
        ))
        .into());
    }

    let bonds_records: HashMap<_, _> = bonds
        .iter()
        .map(|record| (record.pubkey.clone(), record))
        .collect();

    // Readers pin epoch = MAX(epoch), so a half-written epoch hides the previous complete one.
    let tx = psql_client.transaction().await.map_err(pg_transient)?;

    for chunk in bonds_records
        .into_iter()
        .collect::<Vec<_>>()
        .chunks(CHUNK_SIZE)
    {
        let mut param_index = 1;
        let mut params: Vec<Box<dyn ToSql + Sync + Send>> = Vec::new();
        let mut insert_values = String::new();

        for (pubkey, bond) in chunk {
            let placeholders = (param_index..param_index + PARAMS_PER_INSERT)
                .map(|index| format!("${index}"))
                .collect::<Vec<_>>()
                .join(", ");
            insert_values.push_str(&format!("({placeholders}),"));
            param_index += PARAMS_PER_INSERT;

            params.push(Box::new(pubkey));
            params.push(Box::new(&bond.vote_account));
            params.push(Box::new(&bond.authority));
            params.push(Box::new(epoch));
            params.push(Box::new(bond.updated_at));
            params.push(Box::new(bond.cpmpe));
            params.push(Box::new(bond.max_stake_wanted));
            params.push(Box::new(bond.funded_amount));
            params.push(Box::new(bond.effective_amount));
            params.push(Box::new(bond.remaining_witdraw_request_amount));
            params.push(Box::new(bond.remainining_settlement_claim_amount));
            params.push(Box::<SqlSerializableBondType>::new(
                bond.bond_type.clone().into(),
            ));
            params.push(Box::new(bond.inflation_commission_bps));
            params.push(Box::new(bond.mev_commission_bps));
            params.push(Box::new(bond.block_commission_bps));
            params.push(Box::new(bond.fundable_amount));
        }

        insert_values.pop();

        let query = format!(
            "
            INSERT INTO bonds (pubkey, vote_account, authority, epoch, updated_at, cpmpe, max_stake_wanted, funded_amount, effective_amount, remaining_witdraw_request_amount, remainining_settlement_claim_amount, bond_type, inflation_commission_bps, mev_commission_bps, block_commission_bps, fundable_amount)
            VALUES {insert_values}
            ON CONFLICT (pubkey, epoch) DO UPDATE
            SET vote_account = EXCLUDED.vote_account,
                authority = EXCLUDED.authority,
                updated_at = EXCLUDED.updated_at,
                cpmpe = EXCLUDED.cpmpe,
                max_stake_wanted = EXCLUDED.max_stake_wanted,
                funded_amount = EXCLUDED.funded_amount,
                effective_amount = EXCLUDED.effective_amount,
                remaining_witdraw_request_amount = EXCLUDED.remaining_witdraw_request_amount,
                remainining_settlement_claim_amount = EXCLUDED.remainining_settlement_claim_amount,
                bond_type = EXCLUDED.bond_type,
                inflation_commission_bps = EXCLUDED.inflation_commission_bps,
                mev_commission_bps = EXCLUDED.mev_commission_bps,
                block_commission_bps = EXCLUDED.block_commission_bps,
                fundable_amount = EXCLUDED.fundable_amount
            "
        );

        let params = params
            .iter()
            .map(|param| param.as_ref() as &(dyn ToSql + Sync))
            .collect::<Vec<_>>();
        tx.query(&query, &params).await.map_err(pg_transient)?;
    }

    tx.commit().await.map_err(pg_transient)?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(bond_type: BondType, epoch: u64, funded_amount: Decimal) -> ValidatorBondRecord {
        ValidatorBondRecord {
            pubkey: solana_sdk::pubkey::Pubkey::new_unique().to_string(),
            vote_account: solana_sdk::pubkey::Pubkey::new_unique().to_string(),
            authority: solana_sdk::pubkey::Pubkey::new_unique().to_string(),
            cpmpe: Decimal::ZERO,
            max_stake_wanted: Decimal::ZERO,
            epoch,
            funded_amount,
            effective_amount: funded_amount,
            fundable_amount: None,
            remaining_witdraw_request_amount: Decimal::ZERO,
            remainining_settlement_claim_amount: Decimal::ZERO,
            updated_at: jiff::Timestamp::now(),
            bond_type,
            inflation_commission_bps: None,
            mev_commission_bps: None,
            block_commission_bps: None,
        }
    }

    fn totals(count: u64, funded_amount: Decimal) -> BondTotals {
        BondTotals {
            count,
            funded_amount,
        }
    }

    #[test]
    fn an_empty_collection_is_rejected() {
        assert!(collection_totals(&[]).is_err());
    }

    #[test]
    fn mixed_bond_types_are_rejected() {
        let bonds = [
            record(BondType::Bidding, 900, Decimal::from(1)),
            record(BondType::Institutional, 900, Decimal::from(1)),
        ];
        assert!(collection_totals(&bonds).is_err());
    }

    #[test]
    fn mixed_epochs_are_rejected() {
        let bonds = [
            record(BondType::Bidding, 900, Decimal::from(1)),
            record(BondType::Bidding, 901, Decimal::from(1)),
        ];
        assert!(collection_totals(&bonds).is_err());
    }

    #[test]
    fn duplicate_pubkeys_are_rejected() {
        let bond = record(BondType::Bidding, 900, Decimal::from(1));
        assert!(collection_totals(&[bond.clone(), bond]).is_err());
    }

    #[test]
    fn collection_totals_sum_the_funded_amount() {
        let bonds = [
            record(BondType::Bidding, 900, Decimal::new(15, 1)),
            record(BondType::Bidding, 900, Decimal::from(2)),
        ];
        let (bond_type, epoch, totals) = collection_totals(&bonds).unwrap();
        assert_eq!(bond_type.as_str(), BondType::Bidding.as_str());
        assert_eq!(epoch, 900);
        assert_eq!(
            totals,
            BondTotals {
                count: 2,
                funded_amount: Decimal::new(35, 1)
            }
        );
    }

    #[test]
    fn no_previous_collection_never_collapses() {
        assert_eq!(
            collapse_reason(&totals(0, Decimal::ZERO), &totals(1, Decimal::from(1))),
            None
        );
    }

    #[test]
    fn funded_amount_below_a_tenth_is_a_collapse() {
        assert!(collapse_reason(
            &totals(10, Decimal::from(1000)),
            &totals(10, Decimal::new(9999, 2))
        )
        .is_some());
    }

    #[test]
    fn funded_amount_at_a_tenth_is_stored() {
        assert_eq!(
            collapse_reason(
                &totals(10, Decimal::from(1000)),
                &totals(10, Decimal::from(100))
            ),
            None
        );
    }

    #[test]
    fn bond_count_below_a_tenth_is_a_collapse() {
        assert!(collapse_reason(
            &totals(100, Decimal::from(1000)),
            &totals(9, Decimal::from(1000))
        )
        .is_some());
        assert_eq!(
            collapse_reason(
                &totals(100, Decimal::from(1000)),
                &totals(10, Decimal::from(1000))
            ),
            None
        );
    }

    #[test]
    fn all_zero_funds_after_funded_bonds_is_a_collapse() {
        assert!(
            collapse_reason(&totals(10, Decimal::from(1000)), &totals(10, Decimal::ZERO)).is_some()
        );
    }
}
