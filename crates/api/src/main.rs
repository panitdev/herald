use clap::Parser;
use diesel_migrations::{embed_migrations, EmbeddedMigrations};
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt, EnvFilter, Layer};

mod addresses;
mod auth;
mod blob_store;
mod cli;
mod config;
mod db;
mod directories;
mod domains;
mod email;
mod error;
mod ids;
mod mail;
mod mail_domains;
mod mail_parser;
mod mailboxes;
mod models;
mod realtime;
mod receivers;
mod routes;
mod schema;
mod state;
mod units;
mod worker_client;

use mail::{ingest_raw_mail, process_inbound_mail};
use state::AppState;

pub const MIGRATIONS: EmbeddedMigrations = embed_migrations!("migrations");

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Parse first: `--help` and a missing or unknown subcommand exit here,
    // before anything connects.
    let cli = cli::Cli::parse();

    dotenvy::dotenv().ok();

    let fmt = tracing_subscriber::fmt::layer();
    let fmt = if cli.logs_to_stderr() {
        fmt.with_writer(std::io::stderr).boxed()
    } else {
        fmt.boxed()
    };
    tracing_subscriber::registry()
        .with(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "herald_api=debug,tower_http=debug".parse().unwrap()),
        )
        .with(fmt)
        .init();

    cli::run(cli).await
}

/// On startup: fetch any fallback-staged R2 objects that Axum may have missed
/// during downtime and replay them. The scan runs once per receiver that
/// exposes an endpoint, replaying what its worker lists as that receiver's
/// mail. Each receiver's worker must stage into its own bucket (one Wrangler
/// environment per receiver); as a safety net, objects the worker marked as
/// staged by another receiver's current token are skipped, never replayed.
async fn recover_from_r2(state: AppState) {
    use diesel::{QueryDsl, SelectableHelper};
    use diesel_async::RunQueryDsl;

    let receivers_to_scan = {
        let Ok(mut conn) = state.db.get().await else {
            tracing::warn!("recovery: no database connection; skipping scan");
            return;
        };
        match schema::email_receivers::table
            .select(models::email_receiver::EmailReceiverRecord::as_select())
            .load(&mut conn)
            .await
        {
            Ok(rows) => rows,
            Err(error) => {
                tracing::warn!(error = %error, "recovery: failed to list receivers");
                return;
            }
        }
    };

    for receiver in &receivers_to_scan {
        let Some(worker) = receivers::worker_client(&state, receiver) else {
            continue;
        };
        let foreign = receivers_to_scan
            .iter()
            .filter(|other| other.id != receiver.id)
            .map(|other| other.inbound_token_hash.as_str())
            .collect();
        recover_receiver_from_r2(&state, receiver, worker.as_ref(), &foreign).await;
    }
}

async fn recover_receiver_from_r2(
    state: &AppState,
    receiver: &models::email_receiver::EmailReceiverRecord,
    worker: &dyn worker_client::InboundWorkerClient,
    foreign: &std::collections::HashSet<&str>,
) {
    tracing::info!(receiver_id = receiver.id, "starting R2 recovery scan");

    let items = match worker.list_unprocessed().await {
        Ok(items) => items,
        Err(e) => {
            tracing::warn!(receiver_id = receiver.id, error = %e, "recovery: failed to list R2 items");
            return;
        }
    };
    let (items, foreign_count) = worker_client::retain_own(items, foreign);
    if foreign_count > 0 {
        tracing::warn!(
            receiver_id = receiver.id,
            count = foreign_count,
            "recovery: the receiver's worker lists mail staged by another receiver; \
             skipping it (workers sharing an R2 bucket? give each receiver its own)"
        );
    }

    tracing::info!(
        receiver_id = receiver.id,
        count = items.len(),
        "recovery: found R2 items"
    );

    for item in items {
        if let Some(processed) = recovered_by_r2_key(state, &item.key, receiver.id).await {
            if !processed {
                // Retain staging while delivery is suspended or pending. The
                // normal retry queue handles the locally persisted raw mail.
                continue;
            }
            // Processing finished locally; retry any interrupted staging cleanup.
            if let Err(e) = worker.delete_unprocessed(&item.key).await {
                tracing::warn!(
                    key = %item.key,
                    error = %e,
                    "recovery: failed to delete orphaned R2 object"
                );
            } else {
                tracing::debug!(key = %item.key, "recovery: cleaned up orphaned R2 object");
            }
            continue;
        }

        // POST to Axum failed during original delivery — fetch and replay.
        let raw = match worker.get_unprocessed(&item.key).await {
            Ok(raw) => raw,
            Err(e) => {
                tracing::warn!(key = %item.key, error = %e, "recovery: failed to fetch R2 object");
                continue;
            }
        };

        // The worker recorded the envelope recipient as the object's `to`
        // metadata; objects without it are delivered by their headers.
        let envelope = item
            .envelope_to()
            .and_then(|to| mail::normalize_envelope([to]));
        let mail_id = match insert_recovered(state, &raw, &item.key, receiver.id, envelope).await {
            Ok(id) => id,
            Err(e) => {
                tracing::error!(key = %item.key, error = %e, "recovery: failed to insert mail");
                continue;
            }
        };

        tracing::info!(mail_id, key = %item.key, "recovery: replaying missed mail");
        tokio::spawn(process_inbound_mail(state.clone(), mail_id));
    }

    tracing::info!(receiver_id = receiver.id, "R2 recovery scan complete");
}

async fn recovered_by_r2_key(state: &AppState, key: &str, receiver_id: i64) -> Option<bool> {
    use diesel::ExpressionMethods;
    use diesel::QueryDsl;
    use diesel_async::RunQueryDsl;

    let Ok(mut conn) = state.db.get().await else {
        return None;
    };
    let result: Result<Option<chrono::DateTime<chrono::Utc>>, _> = schema::raw_inbound_mails::table
        .filter(schema::raw_inbound_mails::r2_key.eq(key))
        .filter(schema::raw_inbound_mails::receiver_id.eq(receiver_id))
        .select(schema::raw_inbound_mails::processed_at)
        .first(&mut conn)
        .await;
    result.ok().map(|processed_at| processed_at.is_some())
}

async fn insert_recovered(
    state: &AppState,
    raw: &[u8],
    r2_key: &str,
    receiver_id: i64,
    envelope_recipients: Option<Vec<String>>,
) -> Result<i64, error::AppError> {
    ingest_raw_mail(
        state,
        bytes::Bytes::copy_from_slice(raw),
        Some(r2_key),
        Some(receiver_id),
        envelope_recipients,
    )
    .await
}

#[cfg(test)]
mod directory_tests;
