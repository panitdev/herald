//! Mail DNS configuration, the cached Pyratite status, unit liveness, and the
//! single reconcile job.
//!
//! Liveness is computed, never stored: a receiver is live while it is enabled
//! and Pyratite (as last cached) reports its directory's domain verified; a sender
//! additionally needs SPF, DKIM and DMARC to pass. MX is diagnostic only. The
//! job only refreshes the cached Pyratite and DNS status; it never writes units.
use async_trait::async_trait;
use std::collections::BTreeSet;

use diesel::{ExpressionMethods, NullableExpressionMethods, OptionalExtension, QueryDsl};
use diesel_async::{AsyncPgConnection, RunQueryDsl};
use hickory_resolver::{
    proto::{
        op::ResponseCode,
        rr::{RData, RecordType},
        ProtoErrorKind,
    },
    ResolveError, TokioResolver,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

use crate::{
    db::DbPool,
    domains,
    error::AppError,
    models::email_receiver::EmailReceiverRecord,
    schema::{email_receivers, email_senders, mail_domains},
    state::AppState,
};

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MailRecord {
    /// mx, spf, dkim (including provider identity records), or dmarc.
    pub purpose: String,
    pub name: String,
    pub record_type: String,
    pub value: String,
}

/// Per-purpose results: a purpose passes when it is configured and every
/// configured record of it matches DNS.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Checks {
    /// Diagnostic only; never gates inbound.
    pub mx: bool,
    pub spf: bool,
    pub dkim: bool,
    pub dmarc: bool,
}

impl Checks {
    /// Whether the domain may send: SPF, DKIM and DMARC all pass.
    pub fn outbound(&self) -> bool {
        self.spf && self.dkim && self.dmarc
    }
}

#[async_trait]
pub trait Dns: Send + Sync {
    /// Records at `name`; empty when the name or type does not exist. Any
    /// other failure (timeout, SERVFAIL, REFUSED) is an error, so the caller
    /// keeps its last result instead of reading it as "records missing".
    async fn lookup(&self, name: &str, kind: RecordType) -> Result<Vec<String>, AppError>;
}

/// The system resolver, built once and shared by every lookup.
pub struct SystemDns(Option<TokioResolver>);

impl SystemDns {
    pub fn new() -> Self {
        match TokioResolver::builder_tokio() {
            Ok(builder) => Self(Some(builder.build())),
            Err(e) => {
                tracing::error!(error = %e, "system DNS resolver unavailable; mail DNS checks keep their last results");
                Self(None)
            }
        }
    }
}

impl Default for SystemDns {
    fn default() -> Self {
        Self::new()
    }
}

/// NXDOMAIN and NOERROR/NODATA are answers; every other code is a failure.
fn is_empty_answer(code: ResponseCode) -> bool {
    matches!(code, ResponseCode::NXDomain | ResponseCode::NoError)
}

fn no_records(error: &ResolveError) -> bool {
    match error.proto().map(|proto| proto.kind()) {
        Some(ProtoErrorKind::NoRecordsFound { response_code, .. }) => {
            is_empty_answer(*response_code)
        }
        _ => false,
    }
}

#[async_trait]
impl Dns for SystemDns {
    async fn lookup(&self, name: &str, kind: RecordType) -> Result<Vec<String>, AppError> {
        let Some(resolver) = &self.0 else {
            return Err(AppError::ServiceUnavailable("no DNS resolver".into()));
        };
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
            Err(e) if no_records(&e) => Ok(vec![]),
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

/// A record's DNS type, provided it is a valid record of its purpose for
/// `domain`. Needs no DNS: configuration errors are `BadRequest`.
fn validate_record(domain: &str, record: &MailRecord) -> Result<RecordType, AppError> {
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
    Ok(kind)
}

/// Validate a whole record set for `domain` without querying DNS.
pub fn validate_records(domain: &str, records: &[MailRecord]) -> Result<(), AppError> {
    let domain = domain.to_ascii_lowercase();
    records
        .iter()
        .try_for_each(|record| validate_record(&domain, record).map(|_| ()))
}

/// Lookup failures propagate unchanged; configuration errors are `BadRequest`.
async fn check_records(
    domain: &str,
    records: &[MailRecord],
    dns: &dyn Dns,
) -> Result<Checks, AppError> {
    // (configured, every configured record matches) per purpose.
    let mut mx = (false, true);
    let mut spf = (false, true);
    let mut dkim = (false, true);
    let mut dmarc = (false, true);
    for record in records {
        let kind = validate_record(domain, record)?;
        let values = dns.lookup(&record.name, kind).await?;
        let matches = values
            .iter()
            .any(|v| canonical(v, kind) == canonical(&record.value, kind));
        let purpose = match record.purpose.as_str() {
            "mx" => &mut mx,
            "spf" => &mut spf,
            "dkim" => &mut dkim,
            "dmarc" => &mut dmarc,
            _ => unreachable!(),
        };
        purpose.0 = true;
        purpose.1 &= matches;
    }
    let pass = |(configured, matched): (bool, bool)| configured && matched;
    Ok(Checks {
        mx: pass(mx),
        spf: pass(spf),
        dkim: pass(dkim),
        dmarc: pass(dmarc),
    })
}

/// Re-check one domain's mail records and store the result in `check_status`.
///
/// Missing configuration stays pending, including on a fresh deployment. A
/// configuration error resets the checks; a DNS failure (timeout, SERVFAIL)
/// keeps the last result and its `checked_at`, recording only the error.
pub async fn refresh(db: &DbPool, name: &str, dns: &dyn Dns) -> Result<(), AppError> {
    let name = name.to_ascii_lowercase();
    let mut conn = db.get().await?;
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
    let mut conn = db.get().await?;
    // Do not publish a check for configuration changed while DNS was queried.
    let target = mail_domains::table
        .find(&name)
        .filter(mail_domains::records.eq(records));
    let checks = match result {
        Ok(checks) => {
            diesel::update(target)
                .set((
                    mail_domains::check_status.eq(json!(checks)),
                    mail_domains::checked_at.eq(chrono::Utc::now()),
                    mail_domains::error.eq(None::<String>),
                ))
                .execute(&mut conn)
                .await?;
            checks
        }
        Err(AppError::BadRequest(error)) => {
            diesel::update(target)
                .set((
                    mail_domains::check_status.eq(json!(Checks::default())),
                    mail_domains::checked_at.eq(chrono::Utc::now()),
                    mail_domains::error.eq(Some(&error)),
                ))
                .execute(&mut conn)
                .await?;
            tracing::warn!(domain = name, error, "mail records are misconfigured");
            return Ok(());
        }
        Err(e) => {
            let error = e.to_string();
            diesel::update(target)
                .set(mail_domains::error.eq(Some(&error)))
                .execute(&mut conn)
                .await?;
            tracing::warn!(
                domain = name,
                error,
                "mail DNS check failed; keeping the last result"
            );
            return Ok(());
        }
    };
    if !checks.mx {
        // Reported only: inbound never depends on MX.
        tracing::warn!(domain = name, "MX record does not pass");
    }
    if !checks.outbound() {
        tracing::warn!(
            domain = name,
            ?checks,
            "outbound mail records do not pass; the sender is not live"
        );
    }
    Ok(())
}

/// Cache what Pyratite reports for `directory_id`: its one verified mail domain,
/// or none. Ownership is keyed by domain, so this also takes `domain` from any
/// directory that held it before.
pub async fn record_pyratite_status(
    db: &DbPool,
    directory_id: Uuid,
    domain: Option<&str>,
) -> Result<(), AppError> {
    use diesel_async::AsyncConnection;
    let domain = domain.map(str::to_ascii_lowercase);
    let mut conn = db.get().await?;
    conn.transaction::<(), AppError, _>(|conn| {
        Box::pin(async move {
            let now = chrono::Utc::now();
            let others = mail_domains::table
                .filter(mail_domains::directory_id.eq(directory_id))
                .into_boxed();
            let others = match &domain {
                Some(name) => others.filter(mail_domains::name.ne(name)),
                None => others,
            };
            let released: Vec<String> = others.select(mail_domains::name).load(conn).await?;
            for name in released {
                tracing::info!(domain = name, %directory_id, "Pyratite no longer reports the domain verified for the directory");
                diesel::update(mail_domains::table.find(&name))
                    .set((
                        mail_domains::directory_id.eq(None::<Uuid>),
                        mail_domains::surge_checked_at.eq(now),
                    ))
                    .execute(conn)
                    .await?;
            }
            if let Some(name) = domain {
                // The cache references Herald's registry; a directory Herald
                // has not seen yet (no user, no unit) is registered here.
                diesel::sql_query(
                    "INSERT INTO directories (id) VALUES ($1) ON CONFLICT DO NOTHING",
                )
                .bind::<diesel::sql_types::Uuid, _>(directory_id)
                .execute(conn)
                .await?;
                diesel::insert_into(mail_domains::table)
                    .values(mail_domains::name.eq(&name))
                    .on_conflict_do_nothing()
                    .execute(conn)
                    .await?;
                diesel::update(mail_domains::table.find(&name))
                    .set((
                        mail_domains::directory_id.eq(Some(directory_id)),
                        mail_domains::surge_checked_at.eq(now),
                    ))
                    .execute(conn)
                    .await?;
            }
            Ok(())
        })
    })
    .await
}

/// The directory's mail domain as last cached from Pyratite, with its checks.
pub async fn directory_domain(
    conn: &mut AsyncPgConnection,
    directory_id: Uuid,
) -> Result<Option<(String, Checks)>, AppError> {
    let row: Option<(String, serde_json::Value)> = mail_domains::table
        .filter(mail_domains::directory_id.eq(directory_id))
        .select((mail_domains::name, mail_domains::check_status))
        .first(conn)
        .await
        .optional()?;
    Ok(row.map(|(name, status)| (name, serde_json::from_value(status).unwrap_or_default())))
}

/// A receiver is live while enabled and Pyratite (as cached) reports its
/// directory's domain verified. MX does not count.
pub fn receiver_is_live(enabled: bool, domain: Option<&(String, Checks)>) -> bool {
    enabled && domain.is_some()
}

/// A sender is live under the receiver's conditions plus passing SPF, DKIM and
/// DMARC.
pub fn sender_is_live(enabled: bool, domain: Option<&(String, Checks)>) -> bool {
    enabled && domain.is_some_and(|(_, checks)| checks.outbound())
}

/// Whether `receiver` is live. Reads only Herald's database.
pub async fn receiver_live(
    conn: &mut AsyncPgConnection,
    receiver: &EmailReceiverRecord,
) -> Result<bool, AppError> {
    let domain = directory_domain(conn, receiver.directory_id).await?;
    Ok(receiver_is_live(receiver.enabled, domain.as_ref()))
}

/// Directories whose cached status matters: those with a unit, and those
/// still holding a cached domain.
async fn directories_to_check(state: &AppState) -> Result<BTreeSet<Uuid>, AppError> {
    let mut conn = state.db.get().await?;
    let mut directories: BTreeSet<Uuid> = email_receivers::table
        .select(email_receivers::directory_id)
        .load::<Uuid>(&mut conn)
        .await?
        .into_iter()
        .collect();
    directories.extend(
        email_senders::table
            .select(email_senders::directory_id)
            .load::<Uuid>(&mut conn)
            .await?,
    );
    directories.extend(
        mail_domains::table
            .filter(mail_domains::directory_id.is_not_null())
            .select(mail_domains::directory_id.assume_not_null())
            .load::<Uuid>(&mut conn)
            .await?,
    );
    Ok(directories)
}

/// Refresh the cached Pyratite status per directory, then the mail DNS of every
/// domain a directory holds. A failed Pyratite read or DNS lookup keeps the last
/// result. Units are never written: liveness is computed from this cache.
pub async fn reconcile(state: &AppState, dns: &dyn Dns) -> Result<(), AppError> {
    for directory_id in directories_to_check(state).await? {
        match domains::directory_mail_domain(&state.pyratite, directory_id).await {
            Ok(domain) => {
                record_pyratite_status(&state.db, directory_id, domain.as_deref()).await?
            }
            Err(e) => {
                tracing::warn!(%directory_id, error = %e, "Pyratite domain read failed; keeping the cached status")
            }
        }
    }
    let mut conn = state.db.get().await?;
    let names: Vec<String> = mail_domains::table
        .filter(mail_domains::directory_id.is_not_null())
        .select(mail_domains::name)
        .order(mail_domains::name)
        .load(&mut conn)
        .await?;
    drop(conn);
    for name in names {
        refresh(&state.db, &name, dns).await?;
    }
    Ok(())
}

pub async fn run(state: AppState, dns: std::sync::Arc<dyn Dns>) {
    let mut interval = tokio::time::interval(std::time::Duration::from_secs(180));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        interval.tick().await;
        if let Err(e) = reconcile(&state, dns.as_ref()).await {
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
        assert_eq!(empty, Checks::default());
        let mx = MailRecord {
            purpose: "mx".into(),
            name: "example.test".into(),
            record_type: "MX".into(),
            value: "10 MX.EXAMPLE.TEST".into(),
        };
        let ready = check_records("example.test", &[mx], &DnsAnswer)
            .await
            .unwrap();
        assert!(ready.mx);
        assert!(!ready.outbound());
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
    fn only_nxdomain_and_nodata_read_as_missing_records() {
        assert!(is_empty_answer(ResponseCode::NXDomain));
        assert!(is_empty_answer(ResponseCode::NoError));
        for failure in [
            ResponseCode::ServFail,
            ResponseCode::Refused,
            ResponseCode::FormErr,
            ResponseCode::NotImp,
        ] {
            assert!(!is_empty_answer(failure), "{failure:?}");
        }
    }

    #[test]
    fn older_check_status_reads_as_pending() {
        let old: Checks =
            serde_json::from_value(json!({"inbound": true, "outbound": true})).unwrap_or_default();
        assert_eq!(old, Checks::default());
        let all = Checks {
            mx: false,
            spf: true,
            dkim: true,
            dmarc: true,
        };
        assert!(all.outbound());
        assert!(!Checks {
            dmarc: false,
            ..all
        }
        .outbound());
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
