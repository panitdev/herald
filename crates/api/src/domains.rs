//! Pyratite is the authority for verified domain ownership. Only the reconcile job
//! and unit administration (`crate::units`) read it; mail paths use the cache
//! in `mail_domains`.
use std::sync::Arc;

use chrono::{DateTime, Utc};
use serde::Deserialize;
use uuid::Uuid;

use crate::{config::PyratiteMode, error::AppError};

/// Read access to Pyratite's directory and domain data in any mode. It holds only
/// what the reads need, so admin commands can build one without the server's
/// state; the server keeps one in `AppState`.
#[derive(Clone)]
pub struct PyratiteAccess {
    mode: PyratiteMode,
    http: reqwest::Client,
    /// The embedded engine, which serve also uses as its auth provider. Built
    /// without a browser router, so no maintenance sweep starts here.
    embedded: Option<Arc<pyratite::EmbeddedProvider>>,
}

impl PyratiteAccess {
    /// Remote and test modes open no connection. Embedded mode opens Pyratite's
    /// engine on `database_url`; `session_ttl` is the engine's session lifetime.
    pub async fn connect(
        mode: &PyratiteMode,
        database_url: &str,
        session_ttl: std::time::Duration,
        http: reqwest::Client,
    ) -> anyhow::Result<Self> {
        let embedded = match mode {
            PyratiteMode::Embedded { pepper } => Some(Arc::new(
                pyratite::EmbeddedProvider::new(pyratite::EmbeddedConfig {
                    database_url: secrecy::SecretString::from(database_url.to_owned()),
                    pepper: secrecy::SecretString::from(pepper.clone()),
                    session_ttl,
                    // As in the browser router (`serve_cmd::browser_config`).
                    bare_identifier_directory: Some(crate::directories::DEFAULT_DIRECTORY_ID),
                })
                .await?,
            )),
            _ => None,
        };
        Ok(Self {
            mode: mode.clone(),
            http,
            embedded,
        })
    }

    pub fn embedded(&self) -> Option<&Arc<pyratite::EmbeddedProvider>> {
        self.embedded.as_ref()
    }
}

/// A domain as Pyratite lists it for one directory; the owner is implied.
#[derive(Deserialize)]
struct DirectoryDomain {
    name: String,
    verified_at: Option<DateTime<Utc>>,
}

/// Pyratite allows one domain per directory: no domains, an unverified domain,
/// or (refusing to guess) several domains all mean "no mail domain".
fn single_verified(directory_id: Uuid, domains: Vec<DirectoryDomain>) -> Option<String> {
    if domains.len() > 1 {
        tracing::warn!(%directory_id, count = domains.len(), "Pyratite reports several domains for one directory");
        return None;
    }
    domains
        .into_iter()
        .next()
        .filter(|domain| domain.verified_at.is_some())
        .map(|domain| domain.name.to_ascii_lowercase())
}

/// The directory's mail domain: the one domain Pyratite reports verified for it.
/// `None` when the directory has no domain, an unverified one, or Pyratite does not
/// know the directory. A failed read is `ServiceUnavailable`.
pub async fn directory_mail_domain(
    pyratite: &PyratiteAccess,
    directory_id: Uuid,
) -> Result<Option<String>, AppError> {
    let domains = match &pyratite.mode {
        PyratiteMode::Remote { url, service_token } => {
            let mut endpoint = url::Url::parse(url)
                .map_err(|_| AppError::BadRequest("invalid PYRATITE_URL".into()))?;
            endpoint
                .path_segments_mut()
                .map_err(|_| AppError::BadRequest("invalid PYRATITE_URL".into()))?
                .pop_if_empty()
                .extend(["v1", "directories", &directory_id.to_string(), "domains"]);
            let response = pyratite
                .http
                .get(endpoint)
                .bearer_auth(service_token)
                .send()
                .await
                .map_err(|err| {
                    AppError::ServiceUnavailable(format!(
                        "Pyratite domain_read failed for directory {directory_id}: {err}"
                    ))
                })?;
            if response.status() == reqwest::StatusCode::NOT_FOUND {
                return Ok(None);
            }
            response
                .error_for_status()
                .map_err(|err| {
                    AppError::ServiceUnavailable(format!(
                        "Pyratite domain_read failed for directory {directory_id}: {err}"
                    ))
                })?
                .json::<Vec<DirectoryDomain>>()
                .await
                .map_err(|err| {
                    AppError::ServiceUnavailable(format!(
                        "Pyratite domain list for directory {directory_id} is unreadable: {err}"
                    ))
                })?
        }
        PyratiteMode::Embedded { .. } => {
            let embedded = pyratite.embedded.as_ref().ok_or(AppError::Internal)?;
            match embedded.engine().list_directory_domains(directory_id).await {
                Ok(domains) => domains
                    .into_iter()
                    .map(|domain| DirectoryDomain {
                        name: domain.name,
                        verified_at: domain.verified_at,
                    })
                    .collect(),
                Err(pyratite::AuthError::NotFound) => return Ok(None),
                Err(err) => {
                    return Err(AppError::ServiceUnavailable(format!(
                        "Pyratite domain read failed for directory {directory_id}: {err}"
                    )))
                }
            }
        }
        // The test provider's session directory owns its fixed domain.
        #[cfg(feature = "test-provider")]
        PyratiteMode::Test => {
            let fixture = crate::config::pyratite_test_config();
            if directory_id == fixture.directory_id {
                vec![DirectoryDomain {
                    name: fixture.primary_domain,
                    verified_at: Some(Utc::now()),
                }]
            } else {
                vec![]
            }
        }
    };
    Ok(single_verified(directory_id, domains))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_directory_has_a_mail_domain_only_when_its_one_domain_is_verified() {
        let directory_id = Uuid::new_v4();
        let domain = |name: &str, verified: bool| DirectoryDomain {
            name: name.into(),
            verified_at: verified.then(Utc::now),
        };
        assert_eq!(single_verified(directory_id, vec![]), None);
        assert_eq!(
            single_verified(directory_id, vec![domain("tenant.test", false)]),
            None
        );
        assert_eq!(
            single_verified(directory_id, vec![domain("Tenant.Test", true)]),
            Some("tenant.test".into())
        );
        assert_eq!(
            single_verified(
                directory_id,
                vec![domain("a.test", true), domain("b.test", true)]
            ),
            None
        );
    }

    #[cfg(feature = "test-provider")]
    #[tokio::test]
    async fn the_test_provider_verifies_its_domain_for_the_default_directory() {
        use crate::directories::DEFAULT_DIRECTORY_ID;
        let pyratite = PyratiteAccess::connect(
            &PyratiteMode::Test,
            "",
            std::time::Duration::from_secs(60),
            reqwest::Client::new(),
        )
        .await
        .unwrap();
        assert_eq!(
            crate::config::pyratite_test_config().directory_id,
            DEFAULT_DIRECTORY_ID
        );
        assert_eq!(
            directory_mail_domain(&pyratite, DEFAULT_DIRECTORY_ID)
                .await
                .unwrap(),
            Some("example.test".into())
        );
        assert_eq!(
            directory_mail_domain(&pyratite, Uuid::from_u128(2))
                .await
                .unwrap(),
            None
        );
    }
}
