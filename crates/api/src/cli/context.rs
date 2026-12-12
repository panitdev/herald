//! Setup shared by the subcommands. A command builds only what it uses and
//! never the server's `AppState`: the database from `database_url` (plus
//! `db::init_pool` for queries), and Pyratite reads from `PyratiteAccess::connect`
//! with `PyratiteMode::from_env`, which reads only the Pyratite variables.
use anyhow::Context;
use diesel::Connection;
use diesel_migrations::MigrationHarness;

/// The one variable every database-backed command needs.
pub fn database_url() -> anyhow::Result<String> {
    std::env::var("DATABASE_URL").context("DATABASE_URL must be set")
}

/// Applies pending embedded migrations and returns the versions applied.
pub async fn run_migrations(database_url: &str) -> anyhow::Result<Vec<String>> {
    let database_url = database_url.to_owned();
    tokio::task::spawn_blocking(move || {
        let mut conn = diesel::PgConnection::establish(&database_url)
            .context("failed to connect to Postgres for migrations")?;
        let applied = conn
            .run_pending_migrations(crate::MIGRATIONS)
            .map_err(|err| anyhow::anyhow!("failed to run database migrations: {err}"))?;
        Ok(applied.iter().map(ToString::to_string).collect())
    })
    .await?
}

/// Unit administration for the `receiver`, `sender` and `mail` commands: the
/// database, Snowflake IDs, Pyratite access in the configured mode, and worker
/// clients. Reads `DATABASE_URL`, the Pyratite variables and `SNOWFLAKE_*` only.
pub async fn units() -> anyhow::Result<crate::units::Units> {
    let database_url = database_url()?;
    let mode = crate::config::PyratiteMode::try_from_env().map_err(anyhow::Error::msg)?;
    let http = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .context("failed to build HTTP client")?;
    let session_ttl =
        std::time::Duration::from_secs(crate::config::pyratite_session_ttl_hours() * 3600);
    let pyratite =
        crate::domains::PyratiteAccess::connect(&mode, &database_url, session_ttl, http.clone())
            .await
            .context("failed to build Pyratite access")?;
    let (machine_id, node_id) = crate::config::snowflake_ids();
    Ok(crate::units::Units {
        db: crate::db::init_pool(&database_url).await,
        ids: crate::ids::IdGen::new(machine_id, node_id),
        pyratite,
        workers: std::sync::Arc::new(crate::worker_client::HttpWorkerFactory::new(http)),
    })
}

/// Reads one secret from `input` (the command's stdin): surrounding
/// whitespace, including the trailing newline of `echo` or a file, is
/// dropped. Secrets never come from argv, where `ps` and shell history see
/// them.
pub fn read_secret(input: &mut dyn std::io::Read, what: &str) -> anyhow::Result<String> {
    let mut secret = String::new();
    input
        .read_to_string(&mut secret)
        .with_context(|| format!("failed to read the {what} from stdin"))?;
    let secret = secret.trim();
    anyhow::ensure!(!secret.is_empty(), "no {what} on stdin");
    anyhow::ensure!(
        !secret.contains(['\n', '\r']),
        "the {what} on stdin must be a single line"
    );
    Ok(secret.to_owned())
}

/// Prints a command's result as JSON on stdout; logs go to stderr.
pub fn print_json(value: &impl serde::Serialize) -> anyhow::Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}
