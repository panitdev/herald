//! The directory domain's mail records, and a live check of everything that
//! decides whether the directory's units are live.
use chrono::{DateTime, Utc};
use diesel::{ExpressionMethods, OptionalExtension, QueryDsl};
use diesel_async::RunQueryDsl;
use serde::Serialize;
use serde_json::json;
use uuid::Uuid;

use super::Units;
use crate::{
    domains,
    error::AppError,
    mail_domains::{self, Checks, Dns, MailRecord},
    schema::{email_receivers, email_senders, mail_domains as mail_domains_table},
};

/// A DKIM or provider identity record. Its name is given in full, e.g.
/// `sel._domainkey.example.com` or `_amazonses.example.com`.
#[derive(Clone, Debug)]
pub struct DkimRecord {
    pub name: String,
    /// `TXT` or `CNAME`.
    pub record_type: String,
    pub value: String,
}

/// The expected records. MX, SPF and DMARC names follow from the domain.
#[derive(Clone, Debug, Default)]
pub struct RecordsInput {
    /// MX values, e.g. `10 mx.provider.example.`
    pub mx: Vec<String>,
    pub spf: Option<String>,
    pub dkim: Vec<DkimRecord>,
    pub dmarc: Option<String>,
}

impl RecordsInput {
    fn into_records(self, domain: &str) -> Vec<MailRecord> {
        let record = |purpose: &str, name: String, record_type: &str, value: String| MailRecord {
            purpose: purpose.into(),
            name,
            record_type: record_type.into(),
            value,
        };
        let mut records = Vec::new();
        for value in self.mx {
            records.push(record("mx", domain.into(), "MX", value));
        }
        if let Some(value) = self.spf {
            records.push(record("spf", domain.into(), "TXT", value));
        }
        for dkim in self.dkim {
            records.push(record(
                "dkim",
                dkim.name.trim().trim_end_matches('.').to_ascii_lowercase(),
                &dkim.record_type.to_ascii_uppercase(),
                dkim.value,
            ));
        }
        if let Some(value) = self.dmarc {
            records.push(record("dmarc", format!("_dmarc.{domain}"), "TXT", value));
        }
        records
    }
}

/// The domain's configured records and their last check.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MailStatus {
    pub domain: String,
    pub records: Vec<MailRecord>,
    /// Per-record results. MX is diagnostic only.
    pub checks: Checks,
    /// SPF, DKIM and DMARC all pass: the sender may send.
    pub outbound: bool,
    pub checked_at: Option<DateTime<Utc>>,
    /// The last DNS or configuration error.
    pub error: Option<String>,
    /// When Pyratite last confirmed the domain for the directory.
    pub surge_checked_at: Option<DateTime<Utc>>,
}

/// A unit's switch and computed liveness.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnitStatus {
    pub enabled: bool,
    pub live: bool,
}

/// What `mail check` reports.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MailCheck {
    pub directory_id: Uuid,
    /// The one domain Pyratite reports verified for the directory, read live.
    pub pyratite_domain: Option<String>,
    /// The records and their fresh check; absent without a verified domain.
    pub mail: Option<MailStatus>,
    /// Whether MX passes. Reported only: it never gates inbound.
    pub mx_passing: bool,
    /// Whether SPF, DKIM and DMARC pass, which sending requires.
    pub outbound_passing: bool,
    pub receiver: Option<UnitStatus>,
    pub sender: Option<UnitStatus>,
}

async fn status(units: &Units, domain: &str) -> Result<MailStatus, AppError> {
    let mut conn = units.db.get().await?;
    type Row = (
        serde_json::Value,
        serde_json::Value,
        Option<DateTime<Utc>>,
        Option<String>,
        Option<DateTime<Utc>>,
    );
    let row: Option<Row> = mail_domains_table::table
        .find(domain)
        .select((
            mail_domains_table::records,
            mail_domains_table::check_status,
            mail_domains_table::checked_at,
            mail_domains_table::error,
            mail_domains_table::surge_checked_at,
        ))
        .first(&mut conn)
        .await
        .optional()
        .map_err(|err| AppError::db(err, "units.records.status"))?;
    let (records, checks, checked_at, error, surge_checked_at) = row.ok_or(AppError::NotFound)?;
    let checks: Checks = serde_json::from_value(checks).unwrap_or_default();
    Ok(MailStatus {
        domain: domain.to_owned(),
        // Stored records were validated on the way in; unreadable ones show
        // as none, and the check reports the error.
        records: serde_json::from_value(records).unwrap_or_default(),
        outbound: checks.outbound(),
        checks,
        checked_at,
        error,
        surge_checked_at,
    })
}

impl Units {
    /// Replace the records of the directory's domain, then check them. The
    /// whole set is replaced; a changed set drops the previous results first,
    /// so a sender is never live on records nobody checked.
    pub async fn set_records(
        &self,
        directory_id: Uuid,
        input: RecordsInput,
        dns: &dyn Dns,
    ) -> Result<MailStatus, AppError> {
        let domain = self.verified_domain(directory_id).await?;
        let records = input.into_records(&domain);
        if records.is_empty() {
            return Err(AppError::BadRequest("give at least one mail record".into()));
        }
        mail_domains::validate_records(&domain, &records)?;
        let records = json!(records);
        let mut conn = self.db.get().await?;
        // `verified_domain` cached the row; only a changed set resets checks.
        diesel::update(
            mail_domains_table::table
                .find(&domain)
                .filter(mail_domains_table::records.ne(&records)),
        )
        .set((
            mail_domains_table::records.eq(&records),
            mail_domains_table::check_status.eq(json!(Checks::default())),
            mail_domains_table::checked_at.eq(None::<DateTime<Utc>>),
            mail_domains_table::error.eq(None::<String>),
        ))
        .execute(&mut conn)
        .await
        .map_err(|err| AppError::db(err, "units.records.set"))?;
        drop(conn);
        mail_domains::refresh(&self.db, &domain, dns).await?;
        status(self, &domain).await
    }

    /// The records of the directory's domain and their last check.
    pub async fn show_records(&self, directory_id: Uuid) -> Result<MailStatus, AppError> {
        let domain = self.verified_domain(directory_id).await?;
        status(self, &domain).await
    }

    /// Read the directory's domain from Pyratite, check its mail DNS now, and
    /// report what decides the directory's units' liveness. Both results are
    /// cached, as the reconcile job would.
    pub async fn check_mail(
        &self,
        directory_id: Uuid,
        dns: &dyn Dns,
    ) -> Result<MailCheck, AppError> {
        let pyratite_domain = domains::directory_mail_domain(&self.pyratite, directory_id).await?;
        mail_domains::record_pyratite_status(&self.db, directory_id, pyratite_domain.as_deref())
            .await?;
        let mail = match &pyratite_domain {
            Some(domain) => {
                mail_domains::refresh(&self.db, domain, dns).await?;
                Some(status(self, domain).await?)
            }
            None => None,
        };
        let mut conn = self.db.get().await?;
        let cached = mail_domains::directory_domain(&mut conn, directory_id).await?;
        let receiver = email_receivers::table
            .filter(email_receivers::directory_id.eq(directory_id))
            .select(email_receivers::enabled)
            .first::<bool>(&mut conn)
            .await
            .optional()
            .map_err(|err| AppError::db(err, "units.records.check.receiver"))?
            .map(|enabled| UnitStatus {
                enabled,
                live: mail_domains::receiver_is_live(enabled, cached.as_ref()),
            });
        let sender = email_senders::table
            .filter(email_senders::directory_id.eq(directory_id))
            .select(email_senders::enabled)
            .first::<bool>(&mut conn)
            .await
            .optional()
            .map_err(|err| AppError::db(err, "units.records.check.sender"))?
            .map(|enabled| UnitStatus {
                enabled,
                live: mail_domains::sender_is_live(enabled, cached.as_ref()),
            });
        Ok(MailCheck {
            directory_id,
            pyratite_domain,
            mx_passing: mail.as_ref().is_some_and(|m| m.checks.mx),
            outbound_passing: mail.as_ref().is_some_and(|m| m.outbound),
            mail,
            receiver,
            sender,
        })
    }
}
