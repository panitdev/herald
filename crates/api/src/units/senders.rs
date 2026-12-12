//! A directory's one outbound sender.
use chrono::{DateTime, Utc};
use diesel::{ExpressionMethods, QueryDsl, SelectableHelper};
use diesel_async::{AsyncPgConnection, RunQueryDsl};
use serde::Serialize;
use serde_json::{json, Value};
use uuid::Uuid;

use super::{violates, Units};
use crate::{
    email::{build_sender, EmailProvider},
    error::AppError,
    mail_domains,
    models::email_sender::{EmailSenderRecord, NewEmailSender},
    schema::email_senders,
};

/// A provider and its credentials, as `sender set` stores them.
pub enum SenderConfig {
    Resend {
        api_key: String,
    },
    Ses {
        region: String,
        access_key_id: String,
        secret_access_key: String,
    },
}

impl SenderConfig {
    fn provider(&self) -> EmailProvider {
        match self {
            Self::Resend { .. } => EmailProvider::Resend,
            Self::Ses { .. } => EmailProvider::Ses,
        }
    }

    /// (non-secret config, secret) in the shapes the adapters read.
    fn columns(&self) -> (Value, Value) {
        match self {
            Self::Resend { api_key } => (json!({}), json!({ "api_key": api_key.trim() })),
            Self::Ses {
                region,
                access_key_id,
                secret_access_key,
            } => (
                json!({ "region": region.trim() }),
                json!({
                    "access_key_id": access_key_id.trim(),
                    "secret_access_key": secret_access_key.trim(),
                }),
            ),
        }
    }
}

/// A sender as administration shows it. Never carries credentials.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SenderView {
    pub id: String,
    pub directory_id: Uuid,
    pub provider: String,
    pub display_name: String,
    /// Non-secret provider configuration (the SES region).
    pub config: Value,
    pub has_secret: bool,
    /// The operator's switch.
    pub enabled: bool,
    /// Enabled, Pyratite (as last cached) verifies the directory's domain, and its
    /// SPF, DKIM and DMARC records pass.
    pub live: bool,
    /// The directory's mail domain as last cached from Pyratite.
    pub mail_domain: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

async fn find(
    conn: &mut AsyncPgConnection,
    directory_id: Uuid,
) -> Result<Option<EmailSenderRecord>, AppError> {
    use diesel::OptionalExtension;
    email_senders::table
        .filter(email_senders::directory_id.eq(directory_id))
        .select(EmailSenderRecord::as_select())
        .first(conn)
        .await
        .optional()
        .map_err(|err| AppError::db(err, "units.senders.find"))
}

async fn require(
    conn: &mut AsyncPgConnection,
    directory_id: Uuid,
) -> Result<EmailSenderRecord, AppError> {
    find(conn, directory_id)
        .await?
        .ok_or_else(|| AppError::BadRequest(format!("directory {directory_id} has no sender")))
}

async fn view(
    conn: &mut AsyncPgConnection,
    record: &EmailSenderRecord,
) -> Result<SenderView, AppError> {
    let domain = mail_domains::directory_domain(conn, record.directory_id).await?;
    Ok(SenderView {
        id: record.id.to_string(),
        directory_id: record.directory_id,
        provider: record.provider.clone(),
        display_name: record.display_name.clone(),
        config: record.config.clone(),
        has_secret: record.secret.is_some(),
        enabled: record.enabled,
        live: mail_domains::sender_is_live(record.enabled, domain.as_ref()),
        mail_domain: domain.map(|(name, _)| name),
        created_at: record.created_at,
        updated_at: record.updated_at,
    })
}

impl Units {
    /// Create the directory's sender, or replace its provider and credentials.
    /// Replacing keeps the sender's ID and the operator's `enabled` switch.
    /// Refused when Pyratite reports no verified domain for the directory or the
    /// credentials are incomplete. Returns whether a sender was created.
    pub async fn set_sender(
        &self,
        directory_id: Uuid,
        sender: SenderConfig,
        display_name: Option<&str>,
    ) -> Result<(SenderView, bool), AppError> {
        let provider = sender.provider();
        let (config, secret) = sender.columns();
        // The adapter is the authority on which fields it needs.
        build_sender(reqwest::Client::new(), provider, &config, Some(&secret))?;
        let domain = self.verified_domain(directory_id).await?;
        let display_name = display_name
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned);
        let mut conn = self.db.get().await?;
        let (record, created) = match find(&mut conn, directory_id).await? {
            Some(existing) => {
                let record = diesel::update(email_senders::table.find(existing.id))
                    .set((
                        email_senders::provider.eq(provider.as_str()),
                        email_senders::display_name
                            .eq(display_name.unwrap_or(existing.display_name)),
                        email_senders::config.eq(&config),
                        email_senders::secret.eq(Some(&secret)),
                        email_senders::updated_at.eq(Utc::now()),
                    ))
                    .returning(EmailSenderRecord::as_returning())
                    .get_result(&mut conn)
                    .await
                    .map_err(|err| AppError::db(err, "units.senders.replace"))?;
                (record, false)
            }
            None => {
                let display_name =
                    display_name.unwrap_or_else(|| format!("{domain} {}", provider.as_str()));
                let record = diesel::insert_into(email_senders::table)
                    .values(&NewEmailSender {
                        id: self.ids.next(),
                        directory_id,
                        provider: provider.as_str(),
                        display_name: &display_name,
                        from_address: None,
                        config: config.clone(),
                        secret: Some(secret.clone()),
                    })
                    .returning(EmailSenderRecord::as_returning())
                    .get_result(&mut conn)
                    .await
                    .map_err(|err| {
                        if violates(&err, "idx_email_senders_directory") {
                            AppError::BadRequest(
                                "this directory's sender was created concurrently; retry".into(),
                            )
                        } else {
                            AppError::db(err, "units.senders.create")
                        }
                    })?;
                (record, true)
            }
        };
        Ok((view(&mut conn, &record).await?, created))
    }

    /// Every sender, or the one of `directory_id`.
    pub async fn list_senders(
        &self,
        directory_id: Option<Uuid>,
    ) -> Result<Vec<SenderView>, AppError> {
        let mut conn = self.db.get().await?;
        let mut query = email_senders::table
            .order(email_senders::created_at.asc())
            .select(EmailSenderRecord::as_select())
            .into_boxed();
        if let Some(directory_id) = directory_id {
            query = query.filter(email_senders::directory_id.eq(directory_id));
        }
        let records = query
            .load(&mut conn)
            .await
            .map_err(|err| AppError::db(err, "units.senders.list"))?;
        let mut views = Vec::with_capacity(records.len());
        for record in &records {
            views.push(view(&mut conn, record).await?);
        }
        Ok(views)
    }

    /// Turn the operator's switch.
    pub async fn set_sender_enabled(
        &self,
        directory_id: Uuid,
        enabled: bool,
    ) -> Result<SenderView, AppError> {
        let mut conn = self.db.get().await?;
        let existing = require(&mut conn, directory_id).await?;
        let record = diesel::update(email_senders::table.find(existing.id))
            .set((
                email_senders::enabled.eq(enabled),
                email_senders::updated_at.eq(Utc::now()),
            ))
            .returning(EmailSenderRecord::as_returning())
            .get_result(&mut conn)
            .await
            .map_err(|err| AppError::db(err, "units.senders.enable"))?;
        view(&mut conn, &record).await
    }

    /// Delete the directory's sender. Sent mail is unaffected; the directory
    /// cannot send until a sender is set again.
    pub async fn delete_sender(&self, directory_id: Uuid) -> Result<SenderView, AppError> {
        let mut conn = self.db.get().await?;
        let existing = require(&mut conn, directory_id).await?;
        let shown = view(&mut conn, &existing).await?;
        diesel::delete(email_senders::table.find(existing.id))
            .execute(&mut conn)
            .await
            .map_err(|err| AppError::db(err, "units.senders.delete"))?;
        Ok(shown)
    }
}
