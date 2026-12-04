//! Surge is the authority for verified domain ownership. Only the bootstrap and
//! the reconcile job read it; mail paths use the cache in `mail_domains`.
use std::sync::Arc;

use chrono::{DateTime, Utc};
use serde::Deserialize;
use uuid::Uuid;

use crate::{config::SurgeMode, error::AppError};

/// Read access to Surge's directory and domain data in any mode. It holds only
/// what the reads need, so admin commands can build one without the server's
/// state; the server keeps one in `AppState`.
#[derive(Clone)]
pub struct SurgeAccess {
    mode: SurgeMode,
    http: reqwest::Client,
    /// The embedded engine, which serve also uses as its auth provider. Built
    /// without a browser router, so no maintenance sweep starts here.
    embedded: Option<Arc<surge::EmbeddedProvider>>,
}

impl SurgeAccess {
    /// Remote and test modes open no connection. Embedded mode opens Surge's
    /// engine on `database_url`; `session_ttl` is the engine's session lifetime.
    pub async fn connect(
        mode: &SurgeMode,
        database_url: &str,
        session_ttl: std::time::Duration,
        http: reqwest::Client,
    ) -> anyhow::Result<Self> {
        let embedded = match mode {
            SurgeMode::Embedded { pepper } => Some(Arc::new(
                surge::EmbeddedProvider::new(surge::EmbeddedConfig {
                    database_url: secrecy::SecretString::from(database_url.to_owned()),
                    pepper: secrecy::SecretString::from(pepper.clone()),
                    session_ttl,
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

    pub fn embedded(&self) -> Option<&Arc<surge::EmbeddedProvider>> {
        self.embedded.as_ref()
    }
}

#[derive(Deserialize)]
struct Domain {
    name: String,
    directory_id: Uuid,
    verified_at: Option<DateTime<Utc>>,
}

fn verify(domain: &Domain, name: &str, directory_id: Uuid) -> Result<(), AppError> {
    if domain.name.eq_ignore_ascii_case(name)
        && domain.directory_id == directory_id
        && domain.verified_at.is_some()
    {
        Ok(())
    } else {
        Err(AppError::Forbidden(format!(
            "Surge does not report domain {name} verified for directory {directory_id}"
        )))
    }
}

pub async fn require_verified(
    surge: &SurgeAccess,
    name: &str,
    directory_id: Uuid,
) -> Result<(), AppError> {
    verify(&fetch(surge, name).await?, name, directory_id)
}

async fn fetch(surge: &SurgeAccess, name: &str) -> Result<Domain, AppError> {
    let name = name.to_ascii_lowercase();
    let domain = match &surge.mode {
        SurgeMode::Remote { url, service_token } => {
            let mut endpoint = url::Url::parse(url)
                .map_err(|_| AppError::BadRequest("invalid SURGE_URL".into()))?;
            endpoint
                .path_segments_mut()
                .map_err(|_| AppError::BadRequest("invalid SURGE_URL".into()))?
                .pop_if_empty()
                .extend(["v1", "domains", &name]);
            let response = surge
                .http
                .get(endpoint)
                .bearer_auth(service_token)
                .send()
                .await?;
            if response.status() == reqwest::StatusCode::NOT_FOUND {
                return Err(AppError::Forbidden(format!(
                    "Surge no longer reports domain {name}"
                )));
            }
            response
                .error_for_status()
                .map_err(|err| {
                    AppError::ServiceUnavailable(format!(
                        "Surge domain_read failed for {name}: {err}"
                    ))
                })?
                .json::<Domain>()
                .await?
        }
        SurgeMode::Embedded { .. } => {
            let embedded = surge.embedded.as_ref().ok_or(AppError::Internal)?;
            let domain = embedded
                .engine()
                .get_domain(&name)
                .await
                .map_err(|err| match err {
                    surge::AuthError::NotFound => {
                        AppError::Forbidden(format!("Surge no longer reports domain {name}"))
                    }
                    _ => AppError::ServiceUnavailable(format!(
                        "Surge domain read failed for {name}: {err}"
                    )),
                })?;
            Domain {
                name: domain.name,
                directory_id: domain.directory_id,
                verified_at: domain.verified_at,
            }
        }
        #[cfg(feature = "test-provider")]
        SurgeMode::Test => Domain {
            name: name.clone(),
            directory_id: crate::directories::DEFAULT_DIRECTORY_ID,
            verified_at: Some(Utc::now()),
        },
    };
    Ok(domain)
}

/// A domain as Surge lists it for one directory; the owner is implied.
#[derive(Deserialize)]
struct DirectoryDomain {
    name: String,
    verified_at: Option<DateTime<Utc>>,
}

/// Surge allows one domain per directory: no domains, an unverified domain,
/// or (refusing to guess) several domains all mean "no mail domain".
fn single_verified(directory_id: Uuid, domains: Vec<DirectoryDomain>) -> Option<String> {
    if domains.len() > 1 {
        tracing::warn!(%directory_id, count = domains.len(), "Surge reports several domains for one directory");
        return None;
    }
    domains
        .into_iter()
        .next()
        .filter(|domain| domain.verified_at.is_some())
        .map(|domain| domain.name.to_ascii_lowercase())
}

/// The directory's mail domain: the one domain Surge reports verified for it.
/// `None` when the directory has no domain, an unverified one, or Surge does not
/// know the directory. A failed read is `ServiceUnavailable`.
pub async fn directory_mail_domain(
    surge: &SurgeAccess,
    directory_id: Uuid,
) -> Result<Option<String>, AppError> {
    let domains = match &surge.mode {
        SurgeMode::Remote { url, service_token } => {
            let mut endpoint = url::Url::parse(url)
                .map_err(|_| AppError::BadRequest("invalid SURGE_URL".into()))?;
            endpoint
                .path_segments_mut()
                .map_err(|_| AppError::BadRequest("invalid SURGE_URL".into()))?
                .pop_if_empty()
                .extend(["v1", "directories", &directory_id.to_string(), "domains"]);
            let response = surge
                .http
                .get(endpoint)
                .bearer_auth(service_token)
                .send()
                .await
                .map_err(|err| {
                    AppError::ServiceUnavailable(format!(
                        "Surge domain_read failed for directory {directory_id}: {err}"
                    ))
                })?;
            if response.status() == reqwest::StatusCode::NOT_FOUND {
                return Ok(None);
            }
            response
                .error_for_status()
                .map_err(|err| {
                    AppError::ServiceUnavailable(format!(
                        "Surge domain_read failed for directory {directory_id}: {err}"
                    ))
                })?
                .json::<Vec<DirectoryDomain>>()
                .await
                .map_err(|err| {
                    AppError::ServiceUnavailable(format!(
                        "Surge domain list for directory {directory_id} is unreadable: {err}"
                    ))
                })?
        }
        SurgeMode::Embedded { .. } => {
            let embedded = surge.embedded.as_ref().ok_or(AppError::Internal)?;
            match embedded.engine().list_directory_domains(directory_id).await {
                Ok(domains) => domains
                    .into_iter()
                    .map(|domain| DirectoryDomain {
                        name: domain.name,
                        verified_at: domain.verified_at,
                    })
                    .collect(),
                Err(surge::AuthError::NotFound) => return Ok(None),
                Err(err) => {
                    return Err(AppError::ServiceUnavailable(format!(
                        "Surge domain read failed for directory {directory_id}: {err}"
                    )))
                }
            }
        }
        // The test provider's fixed session directory owns its fixed domain.
        #[cfg(feature = "test-provider")]
        SurgeMode::Test => {
            let fixture = surge::TestConfig::default();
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
    fn only_a_matching_verified_domain_authorizes_bootstrap() {
        let directory_id = Uuid::new_v4();
        let mut domain = Domain {
            name: "tenant.test".into(),
            directory_id,
            verified_at: None,
        };
        assert!(verify(&domain, "tenant.test", directory_id).is_err());
        domain.verified_at = Some(Utc::now());
        assert!(verify(&domain, "TENANT.TEST", directory_id).is_ok());
        assert!(verify(&domain, "tenant.test", Uuid::new_v4()).is_err());
        assert!(verify(&domain, "other.test", directory_id).is_err());
    }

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
}
