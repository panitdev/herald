//! Administration of a directory's mail units: its one receiver, its one
//! sender, and its domain's mail records.
//!
//! The `herald-api receiver|sender|mail` commands are thin wrappers over this
//! module, and the directory-admin UI will call it too, so it never prints,
//! reads stdin or decides who may act: callers authorize, then pass a
//! directory ID. Units are addressed by directory, never by domain; the
//! directory's mail domain is the one domain Surge reports verified for it,
//! read live from Surge here and cached for the mail paths.
use std::sync::Arc;

use uuid::Uuid;

use crate::{
    db::DbPool, domains, domains::SurgeAccess, error::AppError, ids::IdGen, mail_domains,
    worker_client::InboundWorkerFactory,
};

mod receivers;
mod records;
mod senders;

pub use receivers::{ReceiverView, TokenSource};
pub use records::{DkimRecord, RecordsInput};
pub use senders::SenderConfig;

/// What unit administration needs: the database, ID generation, Surge reads
/// and (to look at a receiver's staging before deleting it) worker clients.
#[derive(Clone)]
pub struct Units {
    pub db: DbPool,
    pub ids: IdGen,
    pub surge: SurgeAccess,
    pub workers: Arc<dyn InboundWorkerFactory>,
}

impl Units {
    /// The directory's mail domain, read live from Surge and cached for the
    /// mail paths. Refused when Surge reports no verified domain, which also
    /// catches a directory ID Surge does not know (and so never registers it
    /// in Herald's `directories`).
    async fn verified_domain(&self, directory_id: Uuid) -> Result<String, AppError> {
        let domain = domains::directory_mail_domain(&self.surge, directory_id).await?;
        mail_domains::record_surge_status(&self.db, directory_id, domain.as_deref()).await?;
        domain.ok_or_else(|| {
            AppError::BadRequest(format!(
                "Surge reports no verified domain for directory {directory_id}"
            ))
        })
    }
}

/// Whether `err` violates the named unique constraint.
fn violates(err: &diesel::result::Error, constraint: &str) -> bool {
    matches!(
        err,
        diesel::result::Error::DatabaseError(
            diesel::result::DatabaseErrorKind::UniqueViolation,
            info,
        ) if info.constraint_name() == Some(constraint)
    )
}

#[cfg(test)]
mod tests;
