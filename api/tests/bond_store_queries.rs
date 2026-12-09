//! Exercises `latest_bond_totals`, the collapse guard's view of the stored bonds, against a real
//! Postgres.
//!
//! Skipped unless `TEST_POSTGRES_URL` is set. To run it, follow "Starting Develoment PostgreSQL
//! with Docker" in `api/README.md`, then:
//!
//! TEST_POSTGRES_URL="postgresql://validator-bonds:validator-bonds@localhost:5444/validator-bonds" \
//!   cargo test -p api --test bond_store_queries

use api::repositories::bond::{latest_bond_totals, BondTotals};
use rust_decimal::Decimal;
use tokio_postgres::{Client, NoTls};
use validator_bonds_common::dto::BondType;

/// Far above any real epoch, so a run against a populated database cannot disturb it.
const OLDER: i32 = 900_001;
const NEWER: i32 = 900_002;

async fn clean(client: &Client) {
    client
        .execute(
            "DELETE FROM bonds WHERE epoch BETWEEN $1 AND $2",
            &[&OLDER, &NEWER],
        )
        .await
        .unwrap();
}

async fn insert(client: &Client, pubkey: &str, epoch: i32, funded_amount: Decimal) {
    client
        .execute(
            "INSERT INTO bonds (pubkey, vote_account, authority, epoch, updated_at, cpmpe, max_stake_wanted, funded_amount, effective_amount, remaining_witdraw_request_amount, remainining_settlement_claim_amount, bond_type)
             VALUES ($1, $1, $1, $2, now(), 0, 0, $3, $3, 0, 0, 'institutional')",
            &[&pubkey, &epoch, &funded_amount],
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn latest_bond_totals_read_only_the_newest_epoch_of_the_bond_type() {
    let Ok(url) = std::env::var("TEST_POSTGRES_URL") else {
        eprintln!("TEST_POSTGRES_URL not set, skipping");
        return;
    };
    let (client, connection) = tokio_postgres::connect(&url, NoTls).await.unwrap();
    tokio::spawn(async move { connection.await.unwrap() });

    clean(&client).await;
    insert(&client, "bondStoreOlderA", OLDER, Decimal::from(1_000)).await;
    insert(&client, "bondStoreOlderB", OLDER, Decimal::from(2_000)).await;
    insert(&client, "bondStoreNewerA", NEWER, Decimal::new(15, 1)).await;
    insert(&client, "bondStoreNewerB", NEWER, Decimal::from(3)).await;
    insert(&client, "bondStoreNewerC", NEWER, Decimal::from(5)).await;
    let totals = latest_bond_totals(&client, BondType::Institutional).await;
    clean(&client).await;

    assert_eq!(
        totals.unwrap(),
        BondTotals {
            count: 3,
            funded_amount: Decimal::new(95, 1),
        }
    );
}
