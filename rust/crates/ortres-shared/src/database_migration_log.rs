pub const DATABASE_MIGRATIONS_STARTED_MESSAGE: &str = "Running database migrations";
pub const DATABASE_MIGRATION_PROGRESS_MESSAGE: &str = "Upgrading database";
pub const DATABASE_MIGRATIONS_FINISHED_MESSAGE: &str = "Migrations ran successfully";

pub fn is_running_database_migrations(output: &str) -> bool {
    let last = |needle: &str| output.rfind(needle).map_or(-1i64, |index| index as i64);
    last(DATABASE_MIGRATIONS_STARTED_MESSAGE).max(last(DATABASE_MIGRATION_PROGRESS_MESSAGE))
        > last(DATABASE_MIGRATIONS_FINISHED_MESSAGE)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn detects_a_running_migration_from_the_output_tail() {
        assert!(!is_running_database_migrations(""));
        assert!(is_running_database_migrations(
            "Running database migrations"
        ));
        assert!(!is_running_database_migrations(
            "Running database migrations\nMigrations ran successfully"
        ));
        assert!(is_running_database_migrations(
            "Migrations ran successfully\nUpgrading database 3/5"
        ));
        assert!(is_running_database_migrations(
            "Upgrading database\nMigrations ran successfully\nRunning database migrations"
        ));
    }
}
