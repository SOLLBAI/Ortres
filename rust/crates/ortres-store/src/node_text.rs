use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ValueRef};

/// A TEXT column as Node reads it. SQLite's JSON functions unescape half an emoji to bytes that
/// are not UTF-8, which Node reads as U+FFFD and `String` refuses.
pub(crate) struct NodeText(pub(crate) String);

impl FromSql for NodeText {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        match value {
            ValueRef::Text(bytes) => Ok(Self(String::from_utf8_lossy(bytes).into_owned())),
            _ => Err(FromSqlError::InvalidType),
        }
    }
}
