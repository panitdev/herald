//! Shared parsing for snowflake IDs passed by browser clients.
use crate::error::AppError;
pub fn parse_id(value: &str) -> Result<i64, AppError> {
    value
        .trim()
        .parse()
        .map_err(|_| AppError::BadRequest("id must be a numeric string".into()))
}
