//! Keeping the write-ahead log short without stalling the writer.
//!
//! In WAL mode with `synchronous = NORMAL` a commit is an append to the log.
//! The only fsyncs are in a checkpoint, which copies the log's pages into the
//! database file. SQLite's default runs that checkpoint inside whichever
//! commit takes the log past 1000 pages. The engine has one writer, the
//! broker, so that commit is a published message that waits for two fsyncs and
//! a thousand page writes before it is forwarded: about one publish in 170, at
//! 6 to 30 ms each on the machine this was measured on, against 0.4 ms for the
//! others.
//!
//! The store replaces that with a hook of its own. When the log passes
//! [`BACKGROUND_PAGES`] it asks the engine for a checkpoint from a second
//! connection, which the engine runs on its blocking pool, off the broker's
//! path. A passive checkpoint from another connection never blocks the writer.
//! Between two publishes it copies the whole log, and the writer's next commit
//! starts the log over.
//!
//! A writer that never pauses for as long as a checkpoint takes keeps
//! appending behind the copy, and SQLite only restarts a log that has been
//! copied in full. So the writer still checkpoints for itself at
//! [`INLINE_PAGES`], which bounds the log file. By then the background passes
//! have copied most of it, and the commit that pays waits for the remainder.
//!
//! The log file keeps the longest length it reached until the shutdown flush
//! truncates it, because SQLite overwrites the file from the start instead of
//! shrinking it. `PRAGMA journal_size_limit` would cut it back at each
//! restart, and was measured and left out: the truncate runs inside the
//! writer's commit, which put the 99th percentile at 1000 messages a second
//! back from 1.3 ms to 6 ms and made a saturated broker refuse publishes.
//!
//! A store nobody has offered a background checkpoint to (a test, a tool
//! reading the database) checkpoints in the writer at [`BACKGROUND_PAGES`],
//! which is SQLite's default behaviour.

use std::sync::{Arc, OnceLock};

use rusqlite::Connection;
use rusqlite::hooks::Wal;

use super::EventStoreError;

/// Log length, in pages, at which a background checkpoint is asked for, and
/// the further growth after which it is asked for again. SQLite's own default
/// threshold, so the log is as long at rest as it was before.
pub(crate) const BACKGROUND_PAGES: u32 = 1000;

/// Log length, in pages, at which the writer checkpoints for itself. With
/// 4 KiB pages that is 16 MiB of log. A background pass that is running makes
/// the writer leave it to the next commit, so the file passes this by what is
/// committed during one pass: it reached 20 MiB at 13,000 messages a second
/// on the machine this was measured on.
pub(crate) const INLINE_PAGES: u32 = 4000;

/// What a commit owes the log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Due {
    /// The log is short, or a checkpoint has been asked for and the log has
    /// not grown enough since to ask again.
    Nothing,
    /// Ask for a checkpoint off the writer's path.
    Background,
    /// Checkpoint now, in the writer.
    Inline,
}

/// Follows the log's length from one commit to the next.
#[derive(Debug)]
pub(crate) struct WalPressure {
    /// The log length at which the next background checkpoint is asked for.
    next_background: u32,
}

impl WalPressure {
    pub(crate) const fn new() -> Self {
        Self {
            next_background: BACKGROUND_PAGES,
        }
    }

    /// Decide what the commit that left the log `pages` long owes it.
    /// `background` is whether anyone is listening for a background request.
    pub(crate) const fn after_commit(&mut self, pages: u32, background: bool) -> Due {
        if pages < BACKGROUND_PAGES {
            // The log was restarted, or never got long.
            self.next_background = BACKGROUND_PAGES;
            return Due::Nothing;
        }
        if pages >= INLINE_PAGES || !background {
            return Due::Inline;
        }
        if pages >= self.next_background {
            self.next_background = pages.saturating_add(BACKGROUND_PAGES);
            return Due::Background;
        }
        Due::Nothing
    }
}

/// How the store asks its owner for a background checkpoint.
pub(crate) type Request = Box<dyn Fn() + Send + Sync>;

/// Shared between the store and the writer connection's hook, because the
/// owner registers its listener after the store exists.
pub(crate) type RequestSlot = Arc<OnceLock<Request>>;

/// Take over checkpointing on the writer connection.
///
/// Registering a WAL hook replaces SQLite's automatic checkpoint, which is
/// itself a hook.
pub(crate) fn install(conn: &mut Connection, request: RequestSlot) -> rusqlite::Result<()> {
    let mut pressure = WalPressure::new();
    conn.wal_hook(Some(move |wal: &mut Wal, pages: std::ffi::c_int| {
        let pages = u32::try_from(pages).unwrap_or(0);
        let listener = request.get();
        match pressure.after_commit(pages, listener.is_some()) {
            Due::Nothing => {}
            Due::Background => {
                if let Some(ask) = listener {
                    ask();
                }
            }
            // The commit has already happened. An error returned from here
            // would be reported as the insert's, so a busy checkpoint (the
            // background one is mid-pass) is left for the next commit to retry.
            Due::Inline => {
                let _ = wal.checkpoint();
            }
        }
        Ok(())
    }))
}

/// Open the connection background checkpoints run on.
///
/// It is left at SQLite's default `synchronous = FULL` on purpose. FULL and
/// the writer's NORMAL sync a checkpoint identically, the log before it and
/// the database after; they differ only in what a commit syncs, and this
/// connection never commits.
///
/// SQLite opens a database lazily, and a connection that has never read from
/// it does not know it has a log: a checkpoint from one is a silent no-op.
/// Reading the file's data version is the cheapest read there is. It takes
/// the read lock that makes the connection find the log, and needs no schema.
///
/// That one read also makes SQLite allocate the connection's page cache in
/// bulk, 20 pages or about 87 kB, which a checkpoint never uses: it copies
/// pages from the log to the database file through a buffer of its own.
/// `shrink_memory` hands the cache back.
pub(crate) fn open(path: &std::path::Path) -> rusqlite::Result<Connection> {
    let conn = Connection::open(path)?;
    // A checkpoint that cannot have a lock leaves the work for the next one.
    conn.busy_timeout(std::time::Duration::ZERO)?;
    conn.query_row("PRAGMA data_version", [], |_| Ok(()))?;
    conn.execute_batch("PRAGMA shrink_memory;")?;
    Ok(conn)
}

/// What one background checkpoint found and did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WalCheckpoint {
    /// Pages in the log when the checkpoint ran.
    pub log_pages: u32,
    /// How many of them are now in the database file.
    pub checkpointed_pages: u32,
}

impl WalCheckpoint {
    /// Whether the whole log is in the database file, so that the writer's
    /// next commit can start the log over.
    #[must_use]
    pub const fn complete(&self) -> bool {
        self.checkpointed_pages >= self.log_pages
    }
}

/// Copy as much of the log into the database as can be copied without waiting
/// for anyone. `None` when another checkpoint held the lock.
pub(crate) fn passive(conn: &Connection) -> Result<Option<WalCheckpoint>, EventStoreError> {
    match conn.wal_checkpoint_v2(
        rusqlite::DEFAULT_NAME,
        rusqlite::wal::CheckpointMode::PASSIVE,
    ) {
        Ok((log, checkpointed)) => Ok(Some(WalCheckpoint {
            log_pages: u32::try_from(log).unwrap_or(0),
            checkpointed_pages: u32::try_from(checkpointed).unwrap_or(0),
        })),
        Err(rusqlite::Error::SqliteFailure(e, _))
            if e.code == rusqlite::ErrorCode::DatabaseBusy
                || e.code == rusqlite::ErrorCode::DatabaseLocked =>
        {
            Ok(None)
        }
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::{BACKGROUND_PAGES, Due, INLINE_PAGES, WalPressure};

    #[test]
    fn a_short_log_owes_nothing() {
        let mut pressure = WalPressure::new();
        assert_eq!(pressure.after_commit(0, true), Due::Nothing);
        assert_eq!(
            pressure.after_commit(BACKGROUND_PAGES - 1, true),
            Due::Nothing
        );
    }

    #[test]
    fn a_background_checkpoint_is_asked_for_once_per_step_of_growth() {
        let mut pressure = WalPressure::new();
        assert_eq!(
            pressure.after_commit(BACKGROUND_PAGES, true),
            Due::Background
        );
        // The log keeps growing while the checkpoint runs.
        assert_eq!(
            pressure.after_commit(BACKGROUND_PAGES + 6, true),
            Due::Nothing
        );
        assert_eq!(
            pressure.after_commit(2 * BACKGROUND_PAGES - 1, true),
            Due::Nothing
        );
        assert_eq!(
            pressure.after_commit(2 * BACKGROUND_PAGES, true),
            Due::Background
        );
    }

    #[test]
    fn a_restarted_log_is_measured_from_the_start_again() {
        let mut pressure = WalPressure::new();
        assert_eq!(
            pressure.after_commit(BACKGROUND_PAGES + 300, true),
            Due::Background
        );
        // The checkpoint finished and the writer started the log over.
        assert_eq!(pressure.after_commit(6, true), Due::Nothing);
        assert_eq!(
            pressure.after_commit(BACKGROUND_PAGES, true),
            Due::Background
        );
    }

    #[test]
    fn the_writer_checkpoints_for_itself_at_the_bound() {
        let mut pressure = WalPressure::new();
        assert_eq!(pressure.after_commit(INLINE_PAGES, true), Due::Inline);
        // And keeps trying until the log is restarted.
        assert_eq!(pressure.after_commit(INLINE_PAGES + 6, true), Due::Inline);
    }

    #[test]
    fn a_store_with_no_listener_checkpoints_like_sqlite_does() {
        let mut pressure = WalPressure::new();
        assert_eq!(
            pressure.after_commit(BACKGROUND_PAGES - 1, false),
            Due::Nothing
        );
        assert_eq!(pressure.after_commit(BACKGROUND_PAGES, false), Due::Inline);
        assert_eq!(
            pressure.after_commit(BACKGROUND_PAGES + 6, false),
            Due::Inline
        );
    }
}
