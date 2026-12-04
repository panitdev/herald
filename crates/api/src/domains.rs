//! Surge is the authority for verified domain ownership; never consulted on delivery.
use chrono::{DateTime, Utc};
use serde::Deserialize;
use uuid::Uuid;

use crate::{config::SurgeMode, error::AppError, state::AppState};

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
    state: &AppState,
    name: &str,
    directory_id: Uuid,
) -> Result<(), AppError> {
    verify(&fetch(state, name).await?, name, directory_id)
}

/// The directory Surge reports as the verified owner of `name`.
pub async fn verified_owner(state: &AppState, name: &str) -> Result<Uuid, AppError> {
    let domain = fetch(state, name).await?;
    verify(&domain, name, domain.directory_id)?;
    Ok(domain.directory_id)
}

async fn fetch(state: &AppState, name: &str) -> Result<Domain, AppError> {
    let name = name.to_ascii_lowercase();
    let domain = match &state.config.surge_mode {
        SurgeMode::Remote { url, service_token } => {
            let mut endpoint = url::Url::parse(url)
                .map_err(|_| AppError::BadRequest("invalid SURGE_URL".into()))?;
            endpoint
                .path_segments_mut()
                .map_err(|_| AppError::BadRequest("invalid SURGE_URL".into()))?
                .pop_if_empty()
                .extend(["v1", "domains", &name]);
            let response = state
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
            let embedded = state.embedded_auth.as_ref().ok_or(AppError::Internal)?;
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
}
