use axum::{
    body::Body,
    extract::{ws::WebSocketUpgrade, State},
    http::{header, HeaderMap, Response, StatusCode},
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use bytes::Bytes;
use diesel::{ExpressionMethods, QueryDsl, SelectableHelper};
use diesel_async::RunQueryDsl;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{
    auth::{extract_token, AuthUser},
    error::{ApiResult, AppError},
    models::{
        address::Address,
        user::{UpdateUserProfile, User},
    },
    schema::{addresses, users::dsl::users},
    state::AppState,
};

pub mod chat;
pub mod contacts;
pub mod drops;
pub mod email_receivers;
pub mod email_senders;
pub mod internal;
pub mod mail;
pub mod objects;
pub mod sync;
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/health", get(|| async { Json(json!({ "ok": true })) }))
        .route("/api/me", get(me).patch(update_me))
        .route("/api/logout", post(logout))
        .route("/api/me/avatar", get(me_avatar))
        .route(
            "/api/me/email-senders",
            get(email_senders::list_email_senders),
        )
        .route(
            "/api/me/email-senders/test",
            post(email_senders::send_test_email),
        )
        .route("/api/mail/send", post(mail::send_mail))
        .route(
            "/api/me/email-receivers",
            get(email_receivers::list_email_receivers),
        )
        .route(
            "/chat/conversations",
            get(chat::list_conversations).post(chat::create_conversation),
        )
        .route(
            "/chat/conversations/{id}/messages",
            get(chat::list_messages).post(chat::send_message),
        )
        .route("/api/users/search", get(contacts::search_users))
        .route(
            "/api/contacts",
            get(contacts::list_contacts).post(contacts::add_contact),
        )
        .route(
            "/api/contacts/{user_id}",
            axum::routing::delete(contacts::remove_contact),
        )
        .route("/drops", post(drops::create_drop))
        .route("/drops/{id}", axum::routing::delete(drops::delete_drop))
        .route("/realtime", get(realtime_socket))
        .route("/internal/mail/inbound", post(internal::inbound_mail))
        .route("/sync/bootstrap", post(sync::bootstrap))
        .route("/sync/pull", get(sync::pull))
        .route("/objects/messages/{id}/raw", get(objects::raw_message))
        .route("/objects/messages/{id}/body", get(objects::message_body))
}

/// Revokes the caller's Pyratite session (best-effort) and clears the `pyratite_session` cookie
/// for the configured cookie domain. Unauthenticated calls are a no-op success — logout
/// should never itself require being logged in.
async fn logout(State(state): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    if let Some(raw_token) = extract_token(&headers) {
        if let Some(token) = pyratite::SessionToken::from_raw(&raw_token) {
            if let Err(error) = state.auth.revoke_session(&token).await {
                tracing::warn!(error = %error, "failed to revoke pyratite session during logout");
            }
        }
    }

    let clear_cookie = format!(
        "pyratite_session=; Domain={}; Path=/; Max-Age=0; HttpOnly; Secure; SameSite=Lax",
        state.config.pyratite_cookie_domain
    );

    (StatusCode::NO_CONTENT, [(header::SET_COOKIE, clear_cookie)])
}

async fn realtime_socket(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    ws: WebSocketUpgrade,
) -> ApiResult<impl IntoResponse> {
    let rx = state.realtime.subscribe(user.id);
    Ok(ws.on_upgrade(move |socket| crate::realtime::serve_socket(socket, rx)))
}

#[derive(Serialize)]
struct MeResponse {
    id: String,
    username: String,
    address: String,
    addresses: Vec<AddressResponse>,
    display_name: String,
    avatar_url: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AddressResponse {
    id: String,
    address: String,
    created_at: String,
}

#[derive(Deserialize)]
struct UpdateMeRequest {
    display_name: Option<String>,
    avatar_url: Option<Option<String>>,
}

async fn me(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
) -> ApiResult<Json<MeResponse>> {
    let addresses = load_user_addresses(&state, user.id).await?;
    Ok(Json(me_response(&user, addresses)))
}

async fn me_avatar(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
) -> ApiResult<Response<Body>> {
    let Some(key) = user.avatar_url.as_deref() else {
        return Err(AppError::NotFound);
    };

    if key.starts_with("data:") {
        let blob = decode_data_url(key)?;
        return Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, blob.1)
            .header(header::CACHE_CONTROL, "private, max-age=300")
            .body(Body::from(blob.0))
            .map_err(|_| AppError::Internal);
    }

    let blob = state.blob_store.get(key).await?;
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, blob.content_type)
        .header(header::CACHE_CONTROL, "private, max-age=300")
        .body(Body::from(blob.bytes))
        .map_err(|_| AppError::Internal)
}

async fn update_me(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Json(input): Json<UpdateMeRequest>,
) -> ApiResult<Json<MeResponse>> {
    let mut conn = state.db.get().await?;

    let next_display_name = input
        .display_name
        .as_deref()
        .map(str::trim)
        .unwrap_or(&user.display_name);
    validate_display_name(next_display_name)?;

    let next_avatar_key = match input.avatar_url.as_ref() {
        Some(Some(avatar_data_url)) => {
            let (bytes, content_type) = decode_data_url(avatar_data_url)?;
            validate_avatar_bytes(&bytes)?;
            let key = format!("avatars/{}/profile", user.id);
            state.blob_store.put(&key, bytes, &content_type).await?;
            Some(Some(key))
        }
        Some(None) => {
            if let Some(existing_key) = user.avatar_url.as_deref() {
                if !existing_key.starts_with("data:") {
                    state.blob_store.delete(existing_key).await?;
                }
            }
            Some(None)
        }
        None => None,
    };

    let patch = UpdateUserProfile {
        display_name: input.display_name.as_deref().map(str::trim),
        avatar_url: next_avatar_key.as_ref().map(|value| value.as_deref()),
    };

    let updated = diesel::update(users.filter(crate::schema::users::id.eq(user.id)))
        .set((
            patch,
            crate::schema::users::updated_at.eq(chrono::Utc::now()),
        ))
        .returning(User::as_returning())
        .get_result(&mut conn)
        .await
        .map_err(|err| AppError::db(err, "routes.update_me.update_user_profile"))?;

    let addresses = load_user_addresses(&state, updated.id).await?;

    Ok(Json(me_response(&updated, addresses)))
}

fn me_response(user: &User, addresses: Vec<Address>) -> MeResponse {
    MeResponse {
        id: user.id.to_string(),
        username: user.username.clone(),
        address: user.address.clone(),
        addresses: addresses
            .into_iter()
            .map(|address| address_response(&address))
            .collect(),
        display_name: if user.display_name.trim().is_empty() {
            user.username.clone()
        } else {
            user.display_name.clone()
        },
        avatar_url: avatar_public_url(user),
    }
}

async fn load_user_addresses(state: &AppState, user_id: i64) -> Result<Vec<Address>, AppError> {
    let mut conn = state.db.get().await?;
    load_user_addresses_with_conn(&mut conn, user_id).await
}

async fn load_user_addresses_with_conn(
    conn: &mut diesel_async::AsyncPgConnection,
    user_id: i64,
) -> Result<Vec<Address>, AppError> {
    let address_ids = crate::schema::users::table
        .filter(crate::schema::users::id.eq(user_id))
        .select(crate::schema::users::address_id);

    let rows = addresses::table
        .filter(addresses::id.eq_any(address_ids))
        .order(addresses::created_at.asc())
        .select(Address::as_select())
        .load(conn)
        .await?;

    Ok(rows)
}

fn address_response(address: &Address) -> AddressResponse {
    AddressResponse {
        id: address.id.to_string(),
        address: address.address.clone(),
        created_at: address.created_at.to_rfc3339(),
    }
}

fn validate_display_name(value: &str) -> Result<(), AppError> {
    if value.is_empty() {
        return Err(AppError::BadRequest("display_name is required".into()));
    }
    if value.chars().count() > 80 {
        return Err(AppError::BadRequest(
            "display_name must be 80 characters or fewer".into(),
        ));
    }
    Ok(())
}

fn avatar_public_url(user: &User) -> Option<String> {
    let avatar = user.avatar_url.as_deref()?;
    if avatar.trim().is_empty() {
        return None;
    }

    if avatar.starts_with("data:") {
        return Some(avatar.to_owned());
    }

    Some("/api/me/avatar".to_owned())
}

fn decode_data_url(value: &str) -> Result<(Bytes, String), AppError> {
    let (meta, payload) = value
        .split_once(',')
        .ok_or_else(|| AppError::BadRequest("avatar_url must be a valid data URL".into()))?;
    if !meta.starts_with("data:") || !meta.ends_with(";base64") {
        return Err(AppError::BadRequest(
            "avatar_url must be a base64-encoded data URL".into(),
        ));
    }

    let content_type = meta.trim_start_matches("data:").trim_end_matches(";base64");

    if !matches!(content_type, "image/png" | "image/jpeg" | "image/webp") {
        return Err(AppError::BadRequest(
            "avatar_url must be png, jpeg, or webp".into(),
        ));
    }

    let decoded = STANDARD
        .decode(payload)
        .map_err(|_| AppError::BadRequest("avatar_url is not valid base64".into()))?;

    Ok((Bytes::from(decoded), content_type.to_owned()))
}

fn validate_avatar_bytes(bytes: &Bytes) -> Result<(), AppError> {
    if bytes.is_empty() {
        return Err(AppError::BadRequest("avatar_url cannot be empty".into()));
    }
    if bytes.len() > 256 * 1024 {
        return Err(AppError::BadRequest("avatar_url is too large".into()));
    }
    Ok(())
}
