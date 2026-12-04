//! Exercises `store_bonds` and the bond read against a real Postgres: the `fundable_amount`
//! column in the insert column list, its `ON CONFLICT` update, and `NULL` for YAML without the key.
//!
//! Skipped unless `TEST_POSTGRES_URL` and `PG_SSLROOTCERT` are set. To run it, follow "Starting
//! Develoment PostgreSQL with Docker" in `api/README.md`, then:
//!
//! TEST_POSTGRES_URL="postgresql://validator-bonds:validator-bonds@localhost:5444/validator-bonds" \
//!   PG_SSLROOTCERT=/tmp/validator-bonds-postgres-root-cert.pem \
//!   cargo test -p api --test bond_queries

use api::repositories::bond::{get_bonds_by_type, store_bonds};
use api::repositories::common::CommonStoreOptions;
use jiff::Timestamp;
use rust_decimal::Decimal;
use tokio_postgres::{Client, NoTls};
use validator_bonds_common::dto::{BondType, ValidatorBondRecord};

/// Far above any real epoch, so keys never collide; bond readers serve it while the rows exist.
const EPOCH: u64 = 900_003;

fn record(pubkey: &str, fundable_amount: Option<Decimal>) -> ValidatorBondRecord {
    ValidatorBondRecord {
        pubkey: pubkey.to_string(),
        vote_account: format!("vote-{pubkey}"),
        authority: "authority".to_string(),
        cpmpe: Decimal::ZERO,
        max_stake_wanted: Decimal::ZERO,
        epoch: EPOCH,
        funded_amount: Decimal::new(7, 0),
        effective_amount: Decimal::new(7, 0),
        fundable_amount,
        remaining_witdraw_request_amount: Decimal::ZERO,
        remainining_settlement_claim_amount: Decimal::ZERO,
        updated_at: "2026-12-03T12:00:00Z".parse::<Timestamp>().unwrap(),
        bond_type: BondType::Institutional,
        inflation_commission_bps: None,
        mev_commission_bps: None,
        block_commission_bps: None,
    }
}

async fn store(url: &str, ssl_root_cert: &str, yaml: serde_yaml::Value) {
    let path = std::env::temp_dir().join(format!("bond-queries-{}.yaml", std::process::id()));
    std::fs::write(&path, serde_yaml::to_string(&yaml).unwrap()).unwrap();
    store_bonds(CommonStoreOptions {
        input_path: path.to_string_lossy().into_owned(),
        postgres_url: url.to_string(),
        postgres_ssl_root_cert: ssl_root_cert.to_string(),
    })
    .await
    .unwrap();
    std::fs::remove_file(path).unwrap();
}

async fn clean(client: &Client) {
    client
        .execute("DELETE FROM bonds WHERE epoch = $1", &[&(EPOCH as i32)])
        .await
        .unwrap();
}

async fn fundable_by_pubkey(client: &Client) -> Vec<(String, Option<Decimal>)> {
    let mut stored: Vec<_> = get_bonds_by_type(client, BondType::Institutional)
        .await
        .unwrap()
        .into_iter()
        .map(|record| (record.pubkey, record.fundable_amount))
        .collect();
    stored.sort();
    stored
}

#[tokio::test]
async fn fundable_amount_round_trips_through_postgres() {
    let (Ok(url), Ok(ssl_root_cert)) = (
        std::env::var("TEST_POSTGRES_URL"),
        std::env::var("PG_SSLROOTCERT"),
    ) else {
        eprintln!("TEST_POSTGRES_URL or PG_SSLROOTCERT not set, skipping");
        return;
    };

    let (client, connection) = tokio_postgres::connect(&url, NoTls).await.unwrap();
    tokio::spawn(async move { connection.await.unwrap() });
    clean(&client).await;

    let mut without_key = serde_yaml::to_value(record("bondWithoutKey", None)).unwrap();
    without_key
        .as_mapping_mut()
        .unwrap()
        .remove("fundable_amount")
        .unwrap();
    let with_value =
        serde_yaml::to_value(record("bondWithValue", Some(Decimal::new(5, 0)))).unwrap();
    store(
        &url,
        &ssl_root_cert,
        serde_yaml::Value::Sequence(vec![with_value, without_key]),
    )
    .await;

    assert_eq!(
        fundable_by_pubkey(&client).await,
        vec![
            ("bondWithValue".to_string(), Some(Decimal::new(5, 0))),
            ("bondWithoutKey".to_string(), None),
        ]
    );
    let stored = get_bonds_by_type(&client, BondType::Institutional)
        .await
        .unwrap();
    let without_key = stored
        .iter()
        .find(|record| record.pubkey == "bondWithoutKey")
        .unwrap();
    assert_eq!(
        serde_json::to_value(without_key).unwrap()["fundable_amount"],
        serde_json::Value::Null
    );

    store(
        &url,
        &ssl_root_cert,
        serde_yaml::to_value(vec![record("bondWithValue", Some(Decimal::new(9, 0)))]).unwrap(),
    )
    .await;
    assert_eq!(
        fundable_by_pubkey(&client).await,
        vec![
            ("bondWithValue".to_string(), Some(Decimal::new(9, 0))),
            ("bondWithoutKey".to_string(), None),
        ],
        "the upsert must overwrite fundable_amount"
    );

    clean(&client).await;
}
