//! Unit access follows the user's persisted Surge directory, with no local roles.
use crate::{error::AppError, schema::users};
use diesel::QueryDsl;
use diesel_async::{AsyncPgConnection, RunQueryDsl};
use uuid::Uuid;

/// Surge's default directory, as the tests seed it.
#[cfg(test)]
pub const DEFAULT_DIRECTORY_ID: Uuid = Uuid::from_u128(1);

pub async fn for_user(conn: &mut AsyncPgConnection, user_id: i64) -> Result<Uuid, AppError> {
    users::table
        .find(user_id)
        .select(users::directory_id)
        .first(conn)
        .await
        .map_err(|err| AppError::db(err, "directories.for_user"))
}

pub async fn require_member(
    conn: &mut AsyncPgConnection,
    directory_id: Uuid,
    user_id: i64,
) -> Result<(), AppError> {
    if for_user(conn, user_id).await? == directory_id {
        Ok(())
    } else {
        Err(AppError::Forbidden(
            "unit belongs to another directory".into(),
        ))
    }
}
