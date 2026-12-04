//! Mail DNS configuration and the single reconciliation loop. No ownership copy.
use async_trait::async_trait;
use diesel::{ExpressionMethods, QueryDsl, SelectableHelper};
use diesel_async::{AsyncConnection, RunQueryDsl};
use hickory_resolver::{
    proto::rr::{RData, RecordType},
    TokioResolver,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{
    domains,
    error::AppError,
    schema::{email_receivers, email_senders, mail_domains},
    state::AppState,
};

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MailRecord {
    /// mx, spf, dkim (including provider identity records), or dmarc.
    purpose: String,
    name: String,
    record_type: String,
    value: String,
}

#[derive(Default, Clone, Copy, Serialize, Deserialize)]
pub struct Checks {
    pub inbound: bool,
    pub outbound: bool,
}

#[async_trait]
pub trait Dns: Send + Sync {
    async fn lookup(&self, name: &str, kind: RecordType) -> Result<Vec<String>, AppError>;
}

pub struct SystemDns;

#[async_trait]
impl Dns for SystemDns {
    async fn lookup(&self, name: &str, kind: RecordType) -> Result<Vec<String>, AppError> {
        let resolver = TokioResolver::builder_tokio()
            .map_err(|e| AppError::ServiceUnavailable(format!("DNS resolver: {e}")))?
            .build();
        match resolver
            .lookup(format!("{}.", name.trim_end_matches('.')), kind)
            .await
        {
            Ok(answer) => Ok(answer
                .iter()
                .map(|data| match data {
                    // TXT character strings form one value, including split DKIM keys.
                    RData::TXT(txt) => {
                        String::from_utf8_lossy(&txt.txt_data().concat()).into_owned()
                    }
                    other => other.to_string(),
                })
                .collect()),
            Err(e) if e.is_no_records_found() || e.is_nx_domain() => Ok(vec![]),
            Err(e) => Err(AppError::ServiceUnavailable(format!("DNS {name}: {e}"))),
        }
    }
}

fn record_type(record: &MailRecord) -> Result<RecordType, AppError> {
    let kind = match (record.purpose.as_str(), record.record_type.as_str()) {
        ("mx", "MX") => RecordType::MX,
        ("spf" | "dmarc", "TXT") => RecordType::TXT,
        ("dkim", "TXT") => RecordType::TXT,
        ("dkim", "CNAME") => RecordType::CNAME,
        _ => {
            return Err(AppError::BadRequest(
                "invalid mail record purpose/type".into(),
            ))
        }
    };
    if record.name.trim().is_empty() || record.value.trim().is_empty() {
        return Err(AppError::BadRequest("empty mail record name/value".into()));
    }
    Ok(kind)
}

fn canonical(value: &str, kind: RecordType) -> String {
    match kind {
        RecordType::MX | RecordType::CNAME => {
            value.trim().trim_end_matches('.').to_ascii_lowercase()
        }
        _ => value.to_owned(),
    }
}

async fn check_records(
    domain: &str,
    records: &[MailRecord],
    dns: &dyn Dns,
) -> Result<Checks, AppError> {
    let mut mx = false;
    let mut spf = false;
    let mut dkim = false;
    let mut dmarc = false;
    let mut inbound_ok = true;
    let mut outbound_ok = true;
    for record in records {
        let kind = record_type(record)?;
        let name = record.name.trim_end_matches('.').to_ascii_lowercase();
        let expected_name = match record.purpose.as_str() {
            "mx" | "spf" => name == domain,
            "dmarc" => name == format!("_dmarc.{domain}"),
            "dkim" => {
                name.ends_with(&format!("._domainkey.{domain}"))
                    || name == format!("_amazonses.{domain}")
            }
            _ => false,
        };
        if !expected_name {
            return Err(AppError::BadRequest(format!(
                "mail record {name} is not a {} record for {domain}",
                record.purpose
            )));
        }
        let values = dns.lookup(&record.name, kind).await?;
        let matches = values
            .iter()
            .any(|v| canonical(v, kind) == canonical(&record.value, kind));
        match record.purpose.as_str() {
            "mx" => {
                mx = true;
                inbound_ok &= matches;
            }
            "spf" => {
                spf = true;
                outbound_ok &= matches;
            }
            "dkim" => {
                dkim = true;
                outbound_ok &= matches;
            }
            "dmarc" => {
                dmarc = true;
                outbound_ok &= matches;
            }
            _ => unreachable!(),
        }
    }
    Ok(Checks {
        inbound: mx && inbound_ok,
        outbound: spf && dkim && dmarc && outbound_ok,
    })
}

/// Missing configuration stays pending, including on a fresh deployment.
pub async fn refresh(state: &AppState, name: &str, dns: &dyn Dns) -> Result<Checks, AppError> {
    let name = name.to_ascii_lowercase();
    let mut conn = state.db.get().await?;
    diesel::insert_into(mail_domains::table)
        .values(mail_domains::name.eq(&name))
        .on_conflict_do_nothing()
        .execute(&mut conn)
        .await?;
    let records: serde_json::Value = mail_domains::table
        .find(&name)
        .select(mail_domains::records)
        .first(&mut conn)
        .await?;
    drop(conn);
    let result = match serde_json::from_value::<Vec<MailRecord>>(records.clone()) {
        Ok(records) => check_records(&name, &records, dns).await,
        Err(e) => Err(AppError::BadRequest(format!("invalid mail records: {e}"))),
    };
    let checks = result.as_ref().copied().unwrap_or_default();
    let error = result.err().map(|e| e.to_string());
    let mut conn = state.db.get().await?;
    // Do not publish a check for configuration changed while DNS was queried.
    let updated = diesel::update(
        mail_domains::table
            .find(&name)
            .filter(mail_domains::records.eq(records)),
    )
    .set((
        mail_domains::check_status.eq(json!(checks)),
        mail_domains::checked_at.eq(chrono::Utc::now()),
        mail_domains::error.eq(error),
    ))
    .execute(&mut conn)
    .await?;
    Ok(if updated == 1 {
        checks
    } else {
        Checks::default()
    })
}

/// Operator entry point. No session route can administer units. The directory
/// comes from the unit, never from caller-supplied ownership claims.
pub async fn bind(
    state: &AppState,
    unit: &str,
    id: i64,
    name: &str,
    dns: &dyn Dns,
) -> Result<(), AppError> {
    let name = name.trim().trim_end_matches('.').to_ascii_lowercase();
    let mut conn = state.db.get().await?;
    let directory_id = match unit {
        "receiver" => {
            email_receivers::table
                .find(id)
                .select(email_receivers::directory_id)
                .first(&mut conn)
                .await?
        }
        "sender" => {
            email_senders::table
                .find(id)
                .select(email_senders::directory_id)
                .first(&mut conn)
                .await?
        }
        _ => {
            return Err(AppError::BadRequest(
                "unit must be receiver or sender".into(),
            ))
        }
    };
    drop(conn);
    domains::require_verified(state, &name, directory_id).await?;
    let checks = refresh(state, &name, dns).await?;
    let mut conn = state.db.get().await?;
    let updated = if unit == "receiver" {
        diesel::update(
            email_receivers::table
                .find(id)
                .filter(email_receivers::directory_id.eq(directory_id)),
        )
        .set((
            email_receivers::mail_domain.eq(&name),
            email_receivers::is_active.eq(checks.inbound),
            email_receivers::domain_disabled.eq(!checks.inbound),
            email_receivers::updated_at.eq(chrono::Utc::now()),
        ))
        .execute(&mut conn)
        .await?
    } else {
        diesel::update(
            email_senders::table
                .find(id)
                .filter(email_senders::directory_id.eq(directory_id)),
        )
        .set((
            email_senders::mail_domain.eq(&name),
            email_senders::is_active.eq(checks.outbound),
            email_senders::domain_disabled.eq(!checks.outbound),
            email_senders::updated_at.eq(chrono::Utc::now()),
        ))
        .execute(&mut conn)
        .await?
    };
    if updated != 1 {
        return Err(AppError::NotFound);
    }
    tracing::info!(
        unit,
        id,
        domain = name,
        is_active = if unit == "receiver" {
            checks.inbound
        } else {
            checks.outbound
        },
        "mail domain bound"
    );
    Ok(())
}

pub async fn reconcile(state: &AppState, dns: &dyn Dns) -> Result<(), AppError> {
    let mut conn = state.db.get().await?;
    let receivers = email_receivers::table
        .select(crate::models::email_receiver::EmailReceiverRecord::as_select())
        .load(&mut conn)
        .await?;
    let senders = email_senders::table
        .select(crate::models::email_sender::EmailSenderRecord::as_select())
        .load(&mut conn)
        .await?;
    drop(conn);
    let mut pairs = std::collections::BTreeSet::new();
    for (name, directory) in receivers
        .iter()
        .map(|r| (&r.mail_domain, r.directory_id))
        .chain(senders.iter().map(|s| (&s.mail_domain, s.directory_id)))
    {
        if let Some(name) = name {
            pairs.insert((name.to_ascii_lowercase(), directory));
        }
    }
    let mut checked = std::collections::HashMap::new();
    for (name, directory) in pairs {
        let owned = match domains::require_verified(state, &name, directory).await {
            Ok(()) => true,
            Err(e) => {
                tracing::warn!(domain = name, %directory, error = %e, "suspending domain units");
                false
            }
        };
        let checks = if let Some(checks) = checked.get(&name) {
            *checks
        } else {
            let checks = refresh(state, &name, dns).await?;
            checked.insert(name.clone(), checks);
            checks
        };
        let inbound = owned && checks.inbound;
        let outbound = owned && checks.outbound;
        let mut conn = state.db.get().await?;
        conn.transaction::<(), AppError, _>(|conn| Box::pin(async move {
            // Restore only units suspended by this job, preserving operator disables.
            diesel::sql_query("UPDATE email_receivers SET is_active = $3, domain_disabled = NOT $3, updated_at = now() WHERE lower(mail_domain) = $1 AND directory_id = $2 AND (is_active OR domain_disabled)")
                .bind::<diesel::sql_types::Text, _>(&name).bind::<diesel::sql_types::Uuid, _>(directory).bind::<diesel::sql_types::Bool, _>(inbound).execute(conn).await?;
            diesel::sql_query("UPDATE email_senders SET is_active = $3, domain_disabled = NOT $3, updated_at = now() WHERE lower(mail_domain) = $1 AND directory_id = $2 AND (is_active OR domain_disabled)")
                .bind::<diesel::sql_types::Text, _>(&name).bind::<diesel::sql_types::Uuid, _>(directory).bind::<diesel::sql_types::Bool, _>(outbound).execute(conn).await?;
            Ok(())
        })).await?;
    }
    Ok(())
}

pub async fn run(state: AppState) {
    let mut interval = tokio::time::interval(std::time::Duration::from_secs(180));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        interval.tick().await;
        if let Err(e) = reconcile(&state, &SystemDns).await {
            tracing::error!(error = %e, "mail domain reconciliation failed");
        }
        crate::mail::requeue_pending_inbound_mail(state.clone()).await;
        crate::recover_from_r2(state.clone()).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct DnsAnswer;
    #[async_trait]
    impl Dns for DnsAnswer {
        async fn lookup(&self, _: &str, _: RecordType) -> Result<Vec<String>, AppError> {
            Ok(vec!["10 mx.example.test.".into()])
        }
    }

    #[tokio::test]
    async fn mail_readiness_is_directional_and_requires_configuration() {
        let empty = check_records("example.test", &[], &DnsAnswer)
            .await
            .unwrap();
        assert!(!empty.inbound && !empty.outbound);
        let mx = MailRecord {
            purpose: "mx".into(),
            name: "example.test".into(),
            record_type: "MX".into(),
            value: "10 MX.EXAMPLE.TEST".into(),
        };
        let ready = check_records("example.test", &[mx], &DnsAnswer)
            .await
            .unwrap();
        assert!(ready.inbound);
        assert!(!ready.outbound);
    }

    #[tokio::test]
    async fn unrelated_records_cannot_make_a_domain_ready() {
        let mx = MailRecord {
            purpose: "mx".into(),
            name: "other.test".into(),
            record_type: "MX".into(),
            value: "10 mx.example.test.".into(),
        };
        assert!(check_records("example.test", &[mx], &DnsAnswer)
            .await
            .is_err());
    }

    #[test]
    fn txt_values_preserve_case_and_domain_records_ignore_it() {
        assert_eq!(
            canonical("10 MX.EXAMPLE.TEST.", RecordType::MX),
            "10 mx.example.test"
        );
        assert_ne!(
            canonical("p=AbCd", RecordType::TXT),
            canonical("p=abcd", RecordType::TXT)
        );
    }
}
