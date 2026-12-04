use super::context;

/// Applies pending migrations and exits. Needs only `DATABASE_URL`, so it can
/// run before a deploy without the server's secrets.
pub async fn migrate() -> anyhow::Result<()> {
    let applied = context::run_migrations(&context::database_url()?).await?;
    println!(
        "{}",
        serde_json::to_string_pretty(&serde_json::json!({ "applied": applied }))?
    );
    Ok(())
}
