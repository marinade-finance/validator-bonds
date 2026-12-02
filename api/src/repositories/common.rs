use clap::Args;
use openssl::ssl::{SslConnector, SslMethod};
use postgres_openssl::MakeTlsConnector;
use serde::de::DeserializeOwned;
use tokio_postgres::config::SslMode;
use tokio_postgres::error::SqlState;
use tokio_postgres::Client;
use validator_bonds_common::cli_result::CliError;

/// Every store reads its input this way, because `CliResult` logs only what downcasts to a
/// `CliError`: a bare `anyhow::Error` here exits 1 with nothing printed, leaving the pipeline step
/// red with no reason. Critical rather than retry-able — re-reading an unparsable file cannot fix it.
pub fn read_yaml_input<T: DeserializeOwned>(input_path: &str) -> anyhow::Result<T> {
    let input = open_input(input_path)?;
    serde_yaml::from_reader(input).map_err(|error| parse_failed(input_path, error))
}

pub fn read_json_input<T: DeserializeOwned>(input_path: &str) -> anyhow::Result<T> {
    let input = open_input(input_path)?;
    serde_json::from_reader(input).map_err(|error| parse_failed(input_path, error))
}

fn open_input(input_path: &str) -> anyhow::Result<std::fs::File> {
    std::fs::File::open(input_path).map_err(|error| {
        CliError::critical(anyhow::anyhow!("Failed to open {input_path}: {error}")).into()
    })
}

fn parse_failed(input_path: &str, error: impl std::fmt::Display) -> anyhow::Error {
    CliError::critical(anyhow::anyhow!("Failed to parse {input_path}: {error}")).into()
}

pub fn pg_transient(err: tokio_postgres::Error) -> CliError {
    let is_transient = err.is_closed()
        || err.code().is_some_and(is_transient_sql_state)
        || std::error::Error::source(&err)
            .and_then(|s| s.downcast_ref::<std::io::Error>())
            .map(is_transient_io_kind)
            .unwrap_or(false);

    if is_transient {
        CliError::retry_able(err)
    } else {
        CliError::critical(err)
    }
}

// A server answer carries no IO error, yet a lost transaction race or an RDS failover must retry.
fn is_transient_sql_state(code: &SqlState) -> bool {
    matches!(
        *code,
        SqlState::T_R_SERIALIZATION_FAILURE
            | SqlState::T_R_DEADLOCK_DETECTED
            | SqlState::ADMIN_SHUTDOWN
            | SqlState::CRASH_SHUTDOWN
            | SqlState::CANNOT_CONNECT_NOW
    )
}

fn is_transient_io_kind(io: &std::io::Error) -> bool {
    use std::io::ErrorKind::*;
    matches!(
        io.kind(),
        ConnectionRefused
            | ConnectionReset
            | ConnectionAborted
            | NotConnected
            | TimedOut
            | UnexpectedEof
            | Interrupted
            | WouldBlock
    )
}

/// The URL's own `sslmode` is overridden: a server that declines TLS must fail the connection.
pub fn postgres_tls_config(
    postgres_url: &str,
    ssl_root_cert: &str,
) -> anyhow::Result<(tokio_postgres::Config, MakeTlsConnector)> {
    let mut builder = SslConnector::builder(SslMethod::tls())?;
    builder.set_ca_file(ssl_root_cert)?;
    Ok((
        require_tls(postgres_url)?,
        MakeTlsConnector::new(builder.build()),
    ))
}

pub async fn postgres_connect(options: &CommonStoreOptions) -> anyhow::Result<Client> {
    let (config, connector) =
        postgres_tls_config(&options.postgres_url, &options.postgres_ssl_root_cert)
            .map_err(CliError::critical)?;
    let (psql_client, psql_conn) = config.connect(connector).await.map_err(pg_transient)?;
    tokio::spawn(async move {
        if let Err(err) = psql_conn.await {
            log::error!("PSQL connection terminated: {err}");
        }
    });
    Ok(psql_client)
}

fn require_tls(postgres_url: &str) -> anyhow::Result<tokio_postgres::Config> {
    let mut config: tokio_postgres::Config = postgres_url.parse()?;
    config.ssl_mode(SslMode::Require);
    Ok(config)
}

#[derive(Debug, Args)]
pub struct CommonStoreOptions {
    #[arg(long = "input-file")]
    pub input_path: String,

    #[arg(long = "postgres-url")]
    pub postgres_url: String,

    #[arg(long = "postgres-ssl-root-cert", env = "PG_SSLROOTCERT")]
    pub postgres_ssl_root_cert: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use validator_bonds_common::dto::CollectedStakeRecord;

    #[test]
    fn sslmode_is_forced_to_require() {
        for url in [
            "postgresql://u:p@localhost:5432/db",
            "postgresql://u:p@localhost:5432/db?sslmode=disable",
            "postgresql://u:p@localhost:5432/db?sslmode=prefer",
            "postgresql://u:p@localhost:5432/db?sslmode=require",
        ] {
            assert_eq!(
                require_tls(url).unwrap().get_ssl_mode(),
                SslMode::Require,
                "{url}"
            );
        }
    }

    #[test]
    fn an_invalid_url_is_an_error() {
        assert!(require_tls("postgresql://u:p@localhost:notaport/db").is_err());
    }

    fn temp_file(name: &str, content: &[u8]) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("validator-bonds-test-{name}"));
        std::fs::write(&path, content).unwrap();
        path
    }

    /// A `CliError` is what makes the failure appear in the pipeline log at all; a bare
    /// `anyhow::Error` exits 1 silently, which is how these stores used to fail.
    fn assert_logged_and_not_retried(error: &anyhow::Error) {
        assert!(
            matches!(
                error.downcast_ref::<CliError>(),
                Some(CliError::Critical(_))
            ),
            "expected a critical CliError, got: {error}",
        );
    }

    #[test]
    fn a_missing_input_names_the_path_it_could_not_open() {
        let error = read_yaml_input::<Vec<CollectedStakeRecord>>("/nonexistent/collected.yaml")
            .unwrap_err();
        assert!(error.to_string().contains("Failed to open"), "{error}");
        assert!(
            error.to_string().contains("/nonexistent/collected.yaml"),
            "{error}"
        );
        assert_logged_and_not_retried(&error);
    }

    #[test]
    fn malformed_yaml_is_reported_as_critical() {
        let path = temp_file("malformed.yaml", b"- epoch: [unclosed");
        let error =
            read_yaml_input::<Vec<CollectedStakeRecord>>(path.to_str().unwrap()).unwrap_err();
        std::fs::remove_file(&path).unwrap();
        assert!(error.to_string().contains("Failed to parse"), "{error}");
        assert_logged_and_not_retried(&error);
    }

    #[test]
    fn malformed_json_is_reported_as_critical() {
        let path = temp_file("malformed.json", b"{ not json");
        let error = read_json_input::<serde_json::Value>(path.to_str().unwrap()).unwrap_err();
        std::fs::remove_file(&path).unwrap();
        assert!(error.to_string().contains("Failed to parse"), "{error}");
        assert_logged_and_not_retried(&error);
    }

    // A file that parses as the wrong shape is the same class of operator error as a syntax slip.
    #[test]
    fn input_of_the_wrong_shape_is_reported_as_critical() {
        let path = temp_file("wrong-shape.yaml", b"epoch: 1030\n");
        let error =
            read_yaml_input::<Vec<CollectedStakeRecord>>(path.to_str().unwrap()).unwrap_err();
        std::fs::remove_file(&path).unwrap();
        assert!(error.to_string().contains("Failed to parse"), "{error}");
        assert_logged_and_not_retried(&error);
    }

    fn ts(s: &str) -> jiff::Timestamp {
        s.parse().unwrap()
    }

    // bonds-collector writes this YAML and `store-*` reads it back; the stamp must survive both.
    #[test]
    fn collector_yaml_keeps_its_timestamp_bytes() {
        for (input, line) in [
            (
                "2026-01-02T03:04:05.123456789Z",
                "updated_at: 2026-01-02T03:04:05.123456789Z\n",
            ),
            (
                "2026-01-02T03:04:05.100Z",
                "updated_at: 2026-01-02T03:04:05.100Z\n",
            ),
        ] {
            let records = vec![CollectedStakeRecord {
                epoch: 1030,
                slot: 445_356_003,
                label: "direct".to_string(),
                stake_authority: "authority".to_string(),
                vote_account: "voteA".to_string(),
                effective: 1,
                activating: 0,
                deactivating: 0,
                stake_accounts: 1,
                updated_at: ts(input),
            }];
            let yaml = serde_yaml::to_string(&records).unwrap();
            assert!(yaml.contains(line), "{yaml}");

            let path = temp_file("collected-stamp.yaml", yaml.as_bytes());
            let read: Vec<CollectedStakeRecord> = read_yaml_input(path.to_str().unwrap()).unwrap();
            std::fs::remove_file(&path).unwrap();
            assert_eq!(read[0].updated_at, ts(input));
        }
    }

    #[test]
    fn timestamptz_encoding_truncates_toward_the_postgres_epoch() {
        use tokio_postgres::types::{private::BytesMut, ToSql, Type};
        for (input, micros_since_2000) in [
            ("2026-01-02T03:04:05.999999999Z", 820_638_245_999_999i64),
            ("2026-01-02T03:04:05.000000500Z", 820_638_245_000_000),
            ("1999-12-31T23:59:59.999999900Z", 0),
            ("1999-12-31T23:59:59.123456789Z", -876_543),
        ] {
            let mut buf = BytesMut::new();
            ts(input).to_sql(&Type::TIMESTAMPTZ, &mut buf).unwrap();
            assert_eq!(buf.as_ref(), micros_since_2000.to_be_bytes(), "{input}");
        }
    }

    #[test]
    fn a_well_formed_input_parses() {
        let path = temp_file("empty-list.yaml", b"[]\n");
        let records: Vec<CollectedStakeRecord> = read_yaml_input(path.to_str().unwrap()).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert!(records.is_empty());
    }
}
