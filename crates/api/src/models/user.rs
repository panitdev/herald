use chrono::{DateTime, Utc};
use diesel::prelude::*;
use uuid::Uuid;

use crate::schema::users;

#[allow(dead_code)]
#[derive(Debug, Clone, Queryable, Selectable)]
#[diesel(table_name = users)]
#[diesel(check_for_backend(diesel::pg::Pg))]
pub struct User {
    pub id: i64,
    pub identity_id: Uuid,
    pub directory_id: Uuid,
    pub address_id: i64,
    #[diesel(select_expression_type = diesel::expression::SqlLiteral<diesel::sql_types::Text>)]
    #[diesel(select_expression = diesel::dsl::sql::<diesel::sql_types::Text>("(SELECT split_part(a.address, '@', 1) FROM addresses a WHERE a.id = users.address_id)"))]
    pub username: String,
    #[diesel(select_expression_type = diesel::expression::SqlLiteral<diesel::sql_types::Text>)]
    #[diesel(select_expression = diesel::dsl::sql::<diesel::sql_types::Text>("(SELECT a.address::text FROM addresses a WHERE a.id = users.address_id)"))]
    pub address: String,
    pub display_name: String,
    pub avatar_url: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(AsChangeset, Default)]
#[diesel(table_name = users)]
pub struct UpdateUserProfile<'a> {
    pub display_name: Option<&'a str>,
    pub avatar_url: Option<Option<&'a str>>,
}
