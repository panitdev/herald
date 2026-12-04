use crate::{error::AppError, schema::users};
use diesel::{ExpressionMethods, OptionalExtension, QueryDsl};
use diesel_async::{AsyncPgConnection, RunQueryDsl};

pub async fn user_has_address(
    conn: &mut AsyncPgConnection,
    user_id: i64,
    address_id: i64,
) -> Result<bool, AppError> {
    users::table
        .filter(users::id.eq(user_id))
        .filter(users::address_id.eq(address_id))
        .select(users::id)
        .first::<i64>(conn)
        .await
        .optional()
        .map(|row| row.is_some())
        .map_err(|err| AppError::db(err, "addresses.user_has_address"))
}
