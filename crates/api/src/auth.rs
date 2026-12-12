use axum::{
    extract::FromRequestParts,
    http::{header, request::Parts, HeaderMap},
};
use pyratite::{AuthRejection, AuthSession};
use uuid::Uuid;

use crate::{error::AppError, models::user::User, state::AppState};

mod provisioning;

/// Verified Pyratite session identity from the incoming request.
#[derive(Debug, Clone)]
pub struct PyratiteIdentity {
    pub identity_id: Uuid,
    pub username: String,
    pub directory_id: Uuid,
    pub directory_kind: String,
    pub address: String,
    pub address_id: Uuid,
    pub display_name: String,
    pub avatar_url: Option<String>,
}

/// Reads the raw session token out of the `pyratite_session` cookie, falling back to a
/// `Bearer` token in `Authorization`.
pub(crate) fn extract_token(headers: &HeaderMap) -> Option<String> {
    if let Some(cookie_header) = headers.get(header::COOKIE).and_then(|v| v.to_str().ok()) {
        for cookie in cookie_header.split(';') {
            let cookie = cookie.trim();
            if let Some(value) = cookie.strip_prefix("pyratite_session=") {
                return Some(value.to_owned());
            }
        }
    }

    let auth_header = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())?;
    auth_header.strip_prefix("Bearer ").map(str::to_owned)
}

impl FromRequestParts<AppState> for PyratiteIdentity {
    type Rejection = AppError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let AuthSession(session) = AuthSession::from_request_parts(parts, state)
            .await
            .map_err(|rejection| match rejection {
                AuthRejection::Unauthorized(message) => AppError::Unauthorized(message),
                AuthRejection::ServiceUnavailable(message) => AppError::ServiceUnavailable(message),
            })?;

        Ok(PyratiteIdentity {
            identity_id: session.identity.id.into(),
            username: session.claims.username,
            directory_id: session.claims.directory_id,
            directory_kind: session.claims.directory_kind,
            address: session
                .claims
                .address
                .ok_or_else(|| AppError::Unauthorized("session has no mail address".into()))?,
            address_id: session.claims.address_id,
            display_name: session.identity.display_name,
            avatar_url: session.identity.avatar_url.map(|url| url.to_string()),
        })
    }
}

impl PyratiteIdentity {
    /// Returns the local `User` row, provisioning it (with default mailboxes) on first login.
    /// Safe to call concurrently — uses ON CONFLICT DO NOTHING for idempotent inserts.
    pub async fn resolve_user(&self, state: &AppState) -> Result<User, AppError> {
        let mut conn = state.db.get().await?;
        provisioning::resolve_user(&mut conn, &state.ids, self).await
    }
}

/// Fully provisioned authenticated user — use as an Axum extractor in protected handlers.
pub struct AuthUser(pub User);

impl FromRequestParts<AppState> for AuthUser {
    type Rejection = AppError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let identity = PyratiteIdentity::from_request_parts(parts, state).await?;
        let user = identity.resolve_user(state).await?;
        Ok(AuthUser(user))
    }
}
