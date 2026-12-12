//! Unit access follows the user's persisted Pyratite directory, with no local roles.
use crate::{error::AppError, schema::users};
use diesel::QueryDsl;
use diesel_async::{AsyncPgConnection, RunQueryDsl};
use uuid::Uuid;

/// Pyratite's default directory, which every pre-directory row migrated into. Bare
/// identifiers resolve in it, the tests seed it, and the test provider puts its
/// session there.
pub const DEFAULT_DIRECTORY_ID: Uuid = Uuid::from_u128(1);

pub async fn for_user(conn: &mut AsyncPgConnection, user_id: i64) -> Result<Uuid, AppError> {
    users::table
        .find(user_id)
        .select(users::directory_id)
        .first(conn)
        .await
        .map_err(|err| AppError::db(err, "directories.for_user"))
}
