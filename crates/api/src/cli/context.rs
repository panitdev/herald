//! Setup shared by the subcommands. A command builds only what it uses and
//! never the server's `AppState`: the database from `database_url` (plus
//! `db::init_pool` for queries), and Surge reads from `SurgeAccess::connect`
//! with `SurgeMode::from_env`, which reads only the Surge variables.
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
