//! Upgrades the database of an older version on a copy, which then takes its place. The database as
//! it was stays beside it under another name, and nothing here deletes it.
//!
//! The caller holds the server's ownership lock. The real name always holds the old database or the
//! finished new one: the old one gets its second name first, and the copy then replaces the name in
//! one step.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Context, bail};
use ortres_db::backup::copy_pages;
use ortres_store::migrations::{
    FIRST_V2_MIGRATION_ID, LATEST_MIGRATION_ID, MIGRATION_MANIFEST, MigrationLog,
    RunMigrationsOptions, run_migration_module, run_migrations,
};
use rusqlite::{Connection, OpenFlags};

use super::new_database::{SIDE_FILES, beside, exists};
use crate::provider::antigravity_installation::free_space::read_disk;

/// Holds only the unfinished copy, so whatever a stopped upgrade left in it can go.
const ASIDE: &str = ".database-upgrade";
const KEPT: &str = "before-upgrade";

/// Migrations add indexes and counts, and each is one transaction in the log.
const SPARE_BYTES: u64 = 64 * 1024 * 1024;

/// What 063 drops.
const DROPPED: (i64, [&str; 6]) = (
    63,
    [
        "projection_thread_activities",
        "projection_turns",
        "projection_thread_proposed_plans",
        "projection_pending_approvals",
        "projection_state",
        "checkpoint_diff_blobs",
    ],
);
/// 141 adds an update for each task it moves.
const MOVES_TASKS: i64 = 141;

#[derive(Debug, PartialEq, Eq)]
pub enum History {
    Current,
    Older,
}

/// Whether the database is this version's or one it can upgrade. Any other history is an error.
pub fn history(path: &Path) -> anyhow::Result<History> {
    let recorded = ledger(&open(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?)?;
    let Some((head, _)) = recorded.last() else {
        bail!("it has no migration history");
    };
    if *head == LATEST_MIGRATION_ID {
        return Ok(History::Current);
    }
    older_head(&recorded).map(|_| History::Older)
}

/// The head of a database that has exactly the first migrations of this version.
fn older_head(recorded: &[(i64, String)]) -> anyhow::Result<i64> {
    let head = recorded.last().map_or(0, |(id, _)| *id);
    if head > LATEST_MIGRATION_ID {
        bail!(
            "it is from a newer version: it has migration {head}, and this version ends at {LATEST_MIGRATION_ID}"
        );
    }
    for (index, (id, name)) in recorded.iter().enumerate() {
        if MIGRATION_MANIFEST.get(index) != Some(&(*id, name.as_str())) {
            bail!(
                "its migration history is not the one of this version from {id}_{name} on. A preview version or another build wrote it"
            );
        }
    }
    if head < FIRST_V2_MIGRATION_ID {
        bail!("it is a copy of a V1 database that was never upgraded");
    }
    Ok(head)
}

fn open(path: &Path, access: OpenFlags) -> anyhow::Result<Connection> {
    let database = Connection::open_with_flags(path, access | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    database.execute_batch("PRAGMA busy_timeout = 5000; PRAGMA foreign_keys = ON;")?;
    Ok(database)
}

fn ledger(database: &Connection) -> anyhow::Result<Vec<(i64, String)>> {
    let has_table: bool = database.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'effect_sql_migrations')",
        [],
        |row| row.get(0),
    )?;
    if !has_table {
        return Ok(Vec::new());
    }
    let mut statement = database
        .prepare("SELECT migration_id, name FROM effect_sql_migrations ORDER BY migration_id")?;
    let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Upgrades the older database at `path`. The lines are those the desktop app waits for.
pub fn upgrade(path: &Path, log: &mut dyn FnMut(String)) -> anyhow::Result<()> {
    let folder = path.parent().context("the database has no folder")?;
    // Before the copy, which can take longer than the desktop app waits without this line.
    log(MigrationLog::Started.message().to_owned());
    let kept = Upgrade {
        path,
        folder,
        free: read_disk(folder).map(|(_, free)| free),
        log: &mut *log,
        reached: &mut |_| Ok(()),
    }
    .run();
    let cleaned = clean_up(path);
    let kept = kept?;
    if let Err(error) = cleaned {
        log(format!("Could not remove what the upgrade left: {error:#}"));
    }
    log(format!(
        "The database as it was before is kept at {}",
        kept.display()
    ));
    log(MigrationLog::Finished {
        migrations: Vec::new(),
    }
    .message()
    .to_owned());
    Ok(())
}

/// Removes what an upgrade that was stopped left. Its second name of the database goes only while
/// the first still names the same file.
pub fn clean_up(path: &Path) -> anyhow::Result<()> {
    let folder = path.parent().context("the database has no folder")?;
    match std::fs::remove_dir_all(folder.join(ASIDE)) {
        Err(error) if error.kind() != ErrorKind::NotFound => {
            return Err(error).context("could not remove an unfinished upgrade");
        }
        _ => {}
    }
    if !exists(path)? {
        return Ok(());
    }
    let prefix = kept_prefix(path)?;
    for entry in std::fs::read_dir(folder)? {
        let entry = entry?;
        let is_kept = entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(&prefix));
        if is_kept && is_same_file(path, &entry.path())? {
            std::fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

fn kept_prefix(path: &Path) -> anyhow::Result<String> {
    let stem = path.file_stem().and_then(|stem| stem.to_str());
    Ok(format!(
        "{}.{KEPT}-",
        stem.context("the database has no name")?
    ))
}

#[cfg(unix)]
fn is_same_file(left: &Path, right: &Path) -> std::io::Result<bool> {
    use std::os::unix::fs::MetadataExt as _;
    let (left, right) = (
        std::fs::symlink_metadata(left)?,
        std::fs::symlink_metadata(right)?,
    );
    Ok((left.dev(), left.ino()) == (right.dev(), right.ino()))
}

#[cfg(windows)]
fn is_same_file(left: &Path, right: &Path) -> std::io::Result<bool> {
    let id = |path: &Path| {
        let file = winapi_util::Handle::from_path_any(path)?;
        let information = winapi_util::file::information(&file)?;
        Ok::<_, std::io::Error>((information.volume_serial_number(), information.file_index()))
    };
    Ok(id(left)? == id(right)?)
}

#[cfg(unix)]
fn sync_folder(folder: &Path) -> std::io::Result<()> {
    std::fs::File::open(folder)?.sync_all()
}

/// Windows has no such call for a folder; NTFS journals the names.
#[cfg(not(unix))]
fn sync_folder(_: &Path) -> std::io::Result<()> {
    Ok(())
}

/// Changes with every write that reached the file.
fn stamp(path: &Path) -> std::io::Result<(u64, SystemTime)> {
    let file = std::fs::metadata(path)?;
    Ok((file.len(), file.modified()?))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Copied,
    Migrated,
    Checked,
    Released,
    Kept,
    Swapped,
}

struct Upgrade<'a> {
    path: &'a Path,
    folder: &'a Path,
    /// `None` where the disk cannot tell, as on some network drives.
    free: Option<u64>,
    log: &'a mut dyn FnMut(String),
    /// Fails in the tests to stop there.
    reached: &'a mut dyn FnMut(Step) -> anyhow::Result<()>,
}

impl Upgrade<'_> {
    /// Returns where the database as it was is kept.
    fn run(mut self) -> anyhow::Result<PathBuf> {
        // Commands of the CLI write without the ownership lock. This keeps them out while the copy
        // is made and checked; reading goes on, so that the backup has a connection of its own.
        let holder = open(self.path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        holder.execute_batch("BEGIN IMMEDIATE")?;
        let source = open(self.path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let head = older_head(&ledger(&source)?)?;
        self.check_free_space(&source)?;

        let aside = self.folder.join(ASIDE);
        std::fs::create_dir(&aside)?;
        let copy = aside.join("copy.sqlite");
        self.progress("copying the database");
        copy_pages(&source, self.path, &copy)?;
        (self.reached)(Step::Copied)?;

        self.migrate(&copy)?;
        (self.reached)(Step::Migrated)?;

        self.progress("checking the upgraded copy");
        check(&source, &copy, head)
            .context("the upgraded copy is not right, so the database was left as it was")?;
        // Windows flushes only what is open for writing.
        std::fs::File::options()
            .read(true)
            .write(true)
            .open(&copy)?
            .sync_all()?;
        (self.reached)(Step::Checked)?;

        source.close().map_err(|(_, error)| error)?;
        holder.execute_batch("ROLLBACK")?;
        close_whole(holder).context("another program is using the database")?;
        self.refuse_side_files()?;
        let released = stamp(self.path)?;
        (self.reached)(Step::Released)?;

        let kept = self.keep(head)?;
        sync_folder(self.folder)?;
        (self.reached)(Step::Kept)?;

        self.refuse_side_files()?;
        // A command of the CLI that came and went since then, such as one that revokes a session.
        if stamp(self.path)? != released {
            bail!(
                "another program wrote to the database meanwhile, so it was left as it is. Start again"
            );
        }
        std::fs::rename(&copy, self.path)?;
        sync_folder(self.folder)?;
        (self.reached)(Step::Swapped)?;
        Ok(kept)
    }

    fn progress(&mut self, doing: &str) {
        (self.log)(format!("{}: {doing}", progress_message()));
    }

    fn check_free_space(&self, source: &Connection) -> anyhow::Result<()> {
        let pages: i64 = source.query_row("PRAGMA page_count", [], |row| row.get(0))?;
        let page_size: i64 = source.query_row("PRAGMA page_size", [], |row| row.get(0))?;
        let size = u64::try_from(pages.saturating_mul(page_size))?;
        // The copy, and as much again for the log and the sorting of new indexes.
        let needed = size.saturating_mul(2).saturating_add(SPARE_BYTES);
        match self.free {
            Some(free) if free < needed => bail!(
                "upgrading the database needs {} of free disk space, and {} is free on the disk of {}. The database was not changed",
                megabytes(needed),
                megabytes(free),
                self.folder.display()
            ),
            _ => Ok(()),
        }
    }

    fn migrate(&mut self, copy: &Path) -> anyhow::Result<()> {
        let database = open(copy, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        database.execute_batch(
            "PRAGMA journal_mode = WAL; PRAGMA synchronous = OFF; PRAGMA cache_size = -64000;",
        )?;
        let log = &mut *self.log;
        run_migrations(
            &database,
            RunMigrationsOptions::default(),
            &run_migration_module,
            &mut |entry| {
                // This upgrade says itself where it starts and ends.
                if let MigrationLog::Progress {
                    migration,
                    progress,
                } = &entry
                {
                    log(format!("{}: {migration} ({progress})", entry.message()));
                }
            },
        )?;
        // As Sqlite.ts does at each start: statistics of small tables mislead once they grow.
        let has_statistics: bool = database.query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE name = 'sqlite_stat1')",
            [],
            |row| row.get(0),
        )?;
        if has_statistics {
            database.execute_batch("DELETE FROM sqlite_stat1; ANALYZE sqlite_schema;")?;
        }
        close_whole(database).context("another program is using the copy")
    }

    /// An old log beside the new file would be read into it.
    fn refuse_side_files(&self) -> anyhow::Result<()> {
        for suffix in SIDE_FILES {
            let file = beside(self.path, suffix);
            if exists(&file)? {
                bail!(
                    "another program is using the database: {} is there. The database was not changed",
                    file.display()
                );
            }
        }
        Ok(())
    }

    /// Gives the database its second name.
    fn keep(&self, head: i64) -> anyhow::Result<PathBuf> {
        let today: String = jiff::Timestamp::now()
            .to_string()
            .chars()
            .take("2026-01-01".len())
            .collect();
        let name = format!("{}{head}-{today}", kept_prefix(self.path)?);
        for number in 1..100 {
            let kept = self.folder.join(if number == 1 {
                format!("{name}.sqlite")
            } else {
                format!("{name}-{number}.sqlite")
            });
            match std::fs::hard_link(self.path, &kept) {
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                linked => {
                    linked.with_context(|| {
                        format!("could not keep the database as {}", kept.display())
                    })?;
                    return Ok(kept);
                }
            }
        }
        bail!("there are too many kept databases of today")
    }
}

fn progress_message() -> &'static str {
    MigrationLog::Progress {
        migration: String::new(),
        progress: String::new(),
    }
    .message()
}

fn megabytes(bytes: u64) -> String {
    format!("{} MB", bytes.div_ceil(1_000_000))
}

/// Leaves everything in the one file, which fails while another connection reads.
fn close_whole(database: Connection) -> anyhow::Result<()> {
    let busy: i64 = database.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))?;
    if busy != 0 {
        bail!("it is busy");
    }
    Ok(database.close().map_err(|(_, error)| error)?)
}

/// Reads the copy from the disk again and compares it with the database it was made from.
fn check(source: &Connection, copy: &Path, head: i64) -> anyhow::Result<()> {
    let copy = open(copy, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    let recorded = ledger(&copy)?;
    let recorded: Vec<(i64, &str)> = recorded
        .iter()
        .map(|(id, name)| (*id, name.as_str()))
        .collect();
    if recorded != MIGRATION_MANIFEST {
        bail!("its migration history is not complete");
    }
    let verdict: String = copy.query_row("PRAGMA integrity_check(1)", [], |row| row.get(0))?;
    if verdict != "ok" {
        bail!("SQLite found damage: {verdict}");
    }
    let mut broken = copy.prepare("PRAGMA foreign_key_check")?;
    if let Some(row) = broken.query([])?.next()? {
        let table: String = row.get(0)?;
        bail!("a row of {table} refers to one that does not exist");
    }
    drop(broken);
    compare_counts(source, &copy, head)?;
    close_whole(copy)
}

fn count(database: &Connection, table: &str, condition: &str) -> rusqlite::Result<i64> {
    let table = table.replace('"', "\"\"");
    database.query_row(
        &format!("SELECT COUNT(*) FROM \"{table}\" {condition}"),
        [],
        |row| row.get(0),
    )
}

fn compare_counts(source: &Connection, copy: &Connection, head: i64) -> anyhow::Result<()> {
    // The search index is a view on the messages, in tables whose number of rows is SQLite's own.
    let mut statement = source.prepare(
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\'
           AND name NOT LIKE 'orchestration\\_v2\\_message\\_search%' ESCAPE '\\'
           AND name <> 'effect_sql_migrations'",
    )?;
    let tables = statement
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    let (dropped_by, dropped) = DROPPED;
    for table in tables {
        if head < dropped_by && dropped.contains(&table.as_str()) {
            continue;
        }
        let mut expected = count(source, &table, "")?;
        if head < MOVES_TASKS && table == "agent_task_updates" {
            expected += count(
                source,
                "agent_tasks",
                "WHERE status IN ('backlog', 'completed')",
            )?;
        }
        let found = count(copy, &table, "").with_context(|| format!("{table} is gone"))?;
        if found != expected {
            bail!("{table} has {found} rows instead of {expected}");
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "upgrade_tests.rs"]
mod tests;
