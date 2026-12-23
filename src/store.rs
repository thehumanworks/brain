//! Brain keeps the 0.3 journal path. New tables are additive and never touch the
//! archive. A read (including an unconfigured hook) must not create a database.
use crate::{
    handoff::{self, Erase},
    journal,
    policy::{COMMAND_WAIT, HOOK_WAIT},
    project::{Project, same_identity},
};
use anyhow::{Context, Result, bail, ensure};
use blake2::{Blake2b, Digest, digest::consts::U16};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use std::{
    env, fs,
    io::ErrorKind,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const SCHEMA: &str = "
CREATE TABLE projects (
    project TEXT PRIMARY KEY,
    identity TEXT NOT NULL,
    enabled INTEGER NOT NULL CHECK(enabled IN (0,1))
) WITHOUT ROWID;
CREATE TABLE handoffs (
    project TEXT NOT NULL,
    handle TEXT NOT NULL,
    updated INTEGER NOT NULL,
    data TEXT NOT NULL,
    PRIMARY KEY(project,handle)
) WITHOUT ROWID;
CREATE INDEX handoff_expiry ON handoffs(updated);
CREATE TABLE session_links (
    project TEXT NOT NULL,
    source TEXT NOT NULL,
    updated INTEGER NOT NULL,
    offer TEXT UNIQUE,
    turn TEXT UNIQUE,
    data TEXT NOT NULL,
    PRIMARY KEY(project,source)
) WITHOUT ROWID;
CREATE INDEX session_expiry ON session_links(updated);
PRAGMA user_version=1;";

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

pub fn nonce() -> Result<String> {
    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes)
        .map_err(|err| anyhow::anyhow!("cannot generate reference: {err}"))?;
    Ok(format!("{:032x}", u128::from_be_bytes(bytes)))
}

pub fn digest(text: &str) -> String {
    let bytes: [u8; 16] = Blake2b::<U16>::digest(text.as_bytes()).into();
    format!("{:032x}", u128::from_be_bytes(bytes))
}

pub struct Store {
    pub path: PathBuf,
    pub explicit: Option<PathBuf>,
}

pub(crate) fn suffix(path: &Path, ending: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(ending);
    name.into()
}

fn absolute(path: PathBuf) -> Result<PathBuf> {
    ensure!(!path.as_os_str().is_empty(), "empty database path");
    if path.exists() {
        return Ok(path.canonicalize()?);
    }
    let path = std::path::absolute(path)?;
    let parent = path.parent().context("invalid database path")?;
    Ok(parent
        .canonicalize()
        .unwrap_or_else(|_| parent.to_owned())
        .join(path.file_name().context("missing database name")?))
}

/// The kind of marker file that records the opt-in. 0.4.0 ignores it.
const TRANSCRIPTS: &str = "transcripts";

/// An empty file beside the journal says yes by being there.
fn mark(path: &Path) -> std::io::Result<()> {
    let mut options = fs::OpenOptions::new();
    match options.create_new(true).write(true).mode(0o600).open(path) {
        Err(e) if e.kind() != ErrorKind::AlreadyExists => Err(e),
        _ => Ok(()),
    }
}

fn unmark(path: &Path) -> std::io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

impl Store {
    pub fn resolve(db: Option<&str>) -> Result<Self> {
        let explicit = db
            .map(PathBuf::from)
            .or_else(|| {
                env::var_os("BRAIN_DB")
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from)
            })
            .map(absolute)
            .transpose()?;
        let base = match &explicit {
            Some(path) => path.clone(),
            None => env::var_os("XDG_DATA_HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .or_else(|| env::home_dir().map(|p| p.join(".local/share")))
                .context("set HOME, XDG_DATA_HOME or BRAIN_DB")?
                .join("brain/index.db"),
        };
        Ok(Self {
            path: suffix(&base, ".tasks"),
            explicit,
        })
    }

    fn connection(&self, writable: bool, wait: Duration) -> Result<Connection> {
        ensure!(
            self.path.symlink_metadata()?.is_file(),
            "expected a regular task journal"
        );
        let mode = if writable {
            OpenFlags::SQLITE_OPEN_READ_WRITE
        } else {
            OpenFlags::SQLITE_OPEN_READ_ONLY
        };
        let parent = self
            .path
            .parent()
            .context("missing journal parent")?
            .canonicalize()?;
        let target = parent.join(self.path.file_name().context("missing journal file")?);
        let db = Connection::open_with_flags(
            &target,
            mode | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .with_context(|| format!("cannot open {}", self.path.display()))?;
        db.busy_timeout(wait)?;
        db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA secure_delete=ON;")?;
        Ok(db)
    }

    /// Existing sessions, read-only commands and hooks never perform migrations.
    pub fn existing(&self, writable: bool) -> Result<Option<Connection>> {
        self.existing_within(writable, COMMAND_WAIT)
    }

    pub fn existing_within(&self, writable: bool, wait: Duration) -> Result<Option<Connection>> {
        if !self.path.try_exists()? {
            return Ok(None);
        }
        let mut db = self.connection(writable, wait)?;
        let mut version = schema_version(&db);
        if !writable && version.as_ref().is_err_and(interrupted) {
            // A writer was killed during its commit. SQLite undoes that at the next
            // access, but only through a connection that can write.
            schema_version(&self.connection(true, wait)?)?;
            db = self.connection(false, wait)?;
            version = schema_version(&db);
        }
        let version = version?;
        if version == 0 && (writable || !has_revisions(&db)?) {
            return Ok(None);
        }
        Ok(Some(db))
    }

    pub fn init(&self) -> Result<Connection> {
        let parent = self.path.parent().context("missing database parent")?;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)?;
        match fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&self.path)
        {
            Ok(_) => (),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e.into()),
        }
        let mut db = self.connection(true, COMMAND_WAIT)?;
        if schema_version(&db)? == 0 {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if schema_version(&tx)? == 0 {
                let legacy = has_revisions(&tx)?;
                if !legacy {
                    let count: i64 =
                        tx.query_row("SELECT count(*) FROM sqlite_schema", [], |r| r.get(0))?;
                    ensure!(
                        count == 0,
                        "unrecognized legacy task journal, left unchanged"
                    );
                }
                journal::init(&tx)?;
                if legacy {
                    // A second read connection can snapshot the old file while
                    // BEGIN IMMEDIATE excludes every other writer.
                    let copy = tempfile::NamedTempFile::new_in(parent)?;
                    self.connection(false, COMMAND_WAIT)?.backup(
                        "main",
                        copy.path(),
                        rusqlite::backup::NO_PROGRESS,
                    )?;
                    let first = suffix(&self.path, ".before-0.4");
                    match copy.persist_noclobber(&first) {
                        Ok(_) => (),
                        // A previous interruption or rollback can leave a
                        // snapshot behind. Preserve both copies.
                        Err(e) if e.error.kind() == ErrorKind::AlreadyExists => {
                            let extra = suffix(&first, &format!("-{}", nonce()?));
                            e.file.persist_noclobber(&extra)?;
                            eprintln!(
                                "Saved an additional journal snapshot at {}",
                                extra.display()
                            );
                        }
                        Err(e) => {
                            return Err(e.error)
                                .context("could not save the pre-upgrade journal snapshot");
                        }
                    }
                }
                tx.execute_batch(SCHEMA)?;
            }
            tx.commit()?;
        }
        Ok(db)
    }

    fn marker(&self, kind: &str, project: &Project) -> PathBuf {
        suffix(&self.path, &format!(".{kind}-{}", digest(project.key())))
    }
    fn gap_path(&self, project: &Project) -> PathBuf {
        self.marker("gap", project)
    }

    pub(crate) fn trail_prefix(&self, project: &str) -> PathBuf {
        suffix(&self.path, &format!(".trail-{}-", digest(project)))
    }

    pub(crate) fn trail_of(&self, project: &str, source: &str) -> PathBuf {
        suffix(&self.trail_prefix(project), &digest(source))
    }

    /// What one session did in one project. See handoff/trail.rs.
    pub(crate) fn trail(&self, project: &Project, source: &str) -> PathBuf {
        self.trail_of(project.key(), source)
    }

    pub(crate) fn history_prefix(&self, project: &str) -> PathBuf {
        suffix(&self.path, &format!(".history-{}-", digest(project)))
    }

    /// The turns of one task. `id` is random and stays when a draft gets a name.
    /// See handoff/history.rs.
    pub(crate) fn history_of(&self, project: &str, id: &str) -> PathBuf {
        suffix(&self.history_prefix(project), id)
    }

    /// A busy journal must not make a missed prompt look like a successful save.
    pub fn mark_gap(&self, project: &Project) {
        let _ = mark(&self.gap_path(project));
    }
    pub fn gap(&self, project: &Project) -> bool {
        self.gap_path(project).try_exists().unwrap_or(true)
    }

    /// Whether the user let Brain note where clients keep their session files.
    pub fn transcripts(&self, project: &Project) -> bool {
        self.marker(TRANSCRIPTS, project)
            .try_exists()
            .unwrap_or(false)
    }

    /// Turning it off also erases the recorded paths, and the tool calls, because
    /// a command that read such a file names it. The marker goes first, so that
    /// no hook adds one afterwards.
    pub fn allow_transcripts(&self, project: &Project, allow: bool) -> Result<()> {
        let marker = self.marker(TRANSCRIPTS, project);
        if allow {
            return Ok(mark(&marker)?);
        }
        unmark(&marker)?;
        let Some(mut db) = self.existing(true)? else {
            return Ok(Erase::All.files(self, project.key())?);
        };
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for sql in [
            "UPDATE handoffs SET data=json_remove(data,'$.transcripts') WHERE project=?1",
            "UPDATE session_links SET data=json_remove(data,'$.transcript') WHERE project=?1",
        ] {
            tx.execute(sql, [project.key()])?;
        }
        Erase::Calls.owe(&tx, project.key())?;
        tx.commit()?;
        self.settle(&mut db)
    }

    /// Whether hooks capture here. An error means the journal could not say.
    pub fn enrolled(&self, project: &Project) -> Result<bool> {
        match self.existing_within(false, HOOK_WAIT)? {
            Some(db) => enabled(&db, project),
            None => Ok(false),
        }
    }

    /// Capture stops after a missed event until the user enrolls again.
    pub fn paused(&self, project: &Project) -> bool {
        self.gap(project) && self.enrolled(project).unwrap_or(false)
    }

    pub fn check(&self, project: &Project) -> Result<()> {
        let db = self
            .existing(false)?
            .context("capture is disabled for this project")?;
        ensure!(
            enabled(&db, project)?,
            "capture is disabled or this project has changed"
        );
        ensure!(
            !self.gap(project),
            "missed event, run 'brain install --here' to invalidate old suggestions and re-enable capture"
        );
        Ok(())
    }

    pub fn enroll(&self, project: &Project, enable: bool) -> Result<()> {
        if !enable {
            unmark(&self.marker(TRANSCRIPTS, project))?;
            if !self.path.try_exists()? {
                return Ok(Erase::All.files(self, project.key())?);
            }
        }
        let mut db = self.commit_enrollment(project, enable)?;
        self.settle(&mut db)
    }

    /// The files go after the commit, because a commit can fail.
    fn settle(&self, db: &mut Connection) -> Result<()> {
        handoff::settle(self, db).context(
            "the change is saved, but recorded turns or tool calls can still be on disk. The next brain command tries again to delete them",
        )
    }

    /// Everything about an enrollment that can still fail without a trace.
    pub(crate) fn commit_enrollment(&self, project: &Project, enable: bool) -> Result<Connection> {
        let identity = project.identity()?;
        let mut db = self.init()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let key = project.key();
        if enable {
            ensure_private(&tx)?;
        }
        let old = known_identity(&tx, project)?;
        let replaced = old.as_ref().is_some_and(|id| !same_identity(id, &identity));
        if replaced {
            let any: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM revisions WHERE project=?1)",
                [key],
                |r| r.get(0),
            )?;
            ensure!(
                !any,
                "this path belongs to a different project in the journal, select a fresh --db"
            );
        }
        if !enabled(&tx, project).unwrap_or(false) {
            // A new enrollment is a new choice, even with an old marker about.
            unmark(&self.marker(TRANSCRIPTS, project))?;
        }
        let gap = self.gap(project);
        if !enable || gap || replaced {
            // Re-enrollment never revives an old automatic reference. The
            // append-only journal is retained for explicit inspection.
            tx.execute("DELETE FROM session_links WHERE project=?1", [key])?;
            tx.execute("DELETE FROM handoffs WHERE project=?1", [key])?;
            Erase::All.owe(&tx, key)?;
        }
        tx.execute("INSERT INTO projects VALUES (?1,?2,?3)
                    ON CONFLICT(project) DO UPDATE SET identity=excluded.identity, enabled=excluded.enabled",
                    params![key, identity, enable])?;
        tx.commit()?;
        if gap {
            unmark(&self.gap_path(project))?;
        }
        Ok(db)
    }
}

fn interrupted(e: &anyhow::Error) -> bool {
    let code = e
        .downcast_ref::<rusqlite::Error>()
        .and_then(rusqlite::Error::sqlite_error);
    code.is_some_and(|e| i32::from(e.extended_code) == rusqlite::ffi::SQLITE_READONLY_ROLLBACK)
}

pub fn schema_version(db: &Connection) -> Result<i64> {
    let version: i64 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
    match version {
        0 | 1 => Ok(version),
        _ => bail!("unsupported journal version {version}, update Brain"),
    }
}

fn has_revisions(db: &Connection) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='revisions')",
        [],
        |r| r.get(0),
    )?)
}

fn known_identity(db: &Connection, project: &Project) -> Result<Option<String>> {
    if schema_version(db)? == 0 {
        return Ok(None);
    }
    Ok(db
        .query_row(
            "SELECT identity FROM projects WHERE project=?1",
            [project.key()],
            |r| r.get(0),
        )
        .optional()?)
}

pub fn check_identity(db: &Connection, project: &Project) -> Result<()> {
    if let Some(id) = known_identity(db, project)? {
        ensure!(
            same_identity(&id, &project.identity()?),
            "the checkout at this path has changed, select a fresh --db"
        );
    }
    Ok(())
}

pub fn remember_identity(db: &Connection, project: &Project) -> Result<()> {
    check_identity(db, project)?;
    // Legacy, unverifiable checkouts can still use manual local checkpoints.
    if let Ok(id) = project.identity() {
        db.execute(
            "INSERT OR IGNORE INTO projects VALUES (?1,?2,0)",
            params![project.key(), id],
        )?;
    }
    Ok(())
}

fn ensure_private(db: &Connection) -> Result<()> {
    let path = db.path().context("unknown journal location")?;
    ensure!(
        fs::metadata(path)?.permissions().mode() & 0o077 == 0,
        "automatic capture needs a private journal, restrict group and other access to {path}"
    );
    Ok(())
}

pub fn enabled(db: &Connection, project: &Project) -> Result<bool> {
    if schema_version(db)? == 0 {
        return Ok(false);
    }
    let active = db
        .query_row(
            "SELECT identity FROM projects WHERE project=?1 AND enabled=1",
            [project.key()],
            |r| r.get::<_, String>(0),
        )
        .optional()?;
    if let Some(id) = active {
        ensure_private(db)?;
        return Ok(same_identity(&id, &project.identity()?));
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{MetadataExt, symlink};
    use tempfile::tempdir;

    // policy: record.private, record.no-index
    #[test]
    fn private_and_lazy_without_an_archive() -> Result<()> {
        let t = tempdir()?;
        let path = t.path().join("data/index.db");
        let store = Store::resolve(path.to_str())?;
        let project = Project::discover(t.path())?;
        assert!(store.existing(false)?.is_none());
        assert!(store.check(&project).is_err());
        assert!(!path.parent().unwrap().exists());
        store.enroll(&project, true)?;
        assert!(!path.exists());
        assert_eq!(fs::metadata(path.parent().unwrap())?.mode() & 0o077, 0);
        assert_eq!(fs::metadata(&store.path)?.mode() & 0o077, 0);
        fs::set_permissions(&store.path, fs::Permissions::from_mode(0o644))?;
        assert!(store.check(&project).is_err());
        assert!(store.enroll(&project, true).is_err());
        assert_eq!(fs::metadata(&store.path)?.mode() & 0o777, 0o644);
        Ok(())
    }

    #[test]
    fn additive_migration_preserves_rows_and_takes_one_snapshot() -> Result<()> {
        let tmp = tempdir()?;
        let path = tmp.path().join("archive");
        fs::write(&path, "untouched")?;
        let store = Store::resolve(path.to_str())?;
        let legacy = Connection::open(&store.path)?;
        legacy.execute_batch(include_str!("journal/legacy.sql"))?;
        let row = |c: &Connection| {
            c.query_row(
                "SELECT quote(files)||quote(source)||quote(recorded_at) FROM revisions",
                [],
                |r| r.get::<_, String>(0),
            )
        };
        let first = row(&legacy)?;
        drop(legacy);
        let backup = suffix(&store.path, ".before-0.4");
        assert_eq!(schema_version(&store.existing(false)?.unwrap())?, 0);
        assert!(!backup.exists(), "read should not migrate");
        let migrated = store.init()?;
        assert_eq!(schema_version(&migrated)?, 1);
        assert_eq!(row(&migrated)?, first);
        let snapshot = Connection::open_with_flags(&backup, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        assert_eq!(row(&snapshot)?, first);
        assert_eq!(schema_version(&snapshot)?, 0);
        assert_eq!(fs::metadata(&backup)?.mode() & 0o077, 0);
        let before = fs::read(&backup)?;
        store.init()?;
        assert_eq!(fs::read(&backup)?, before);
        assert_eq!(fs::read_to_string(path)?, "untouched");
        Ok(())
    }

    #[test]
    fn retry_after_an_interrupted_migration_preserves_every_backup() -> Result<()> {
        let t = tempdir()?;
        let store = Store::resolve(t.path().join("base").to_str())?;
        Connection::open(&store.path)?.execute_batch(include_str!("journal/legacy.sql"))?;
        let backup = suffix(&store.path, ".before-0.4");
        fs::write(&backup, "previous copy")?;
        let db = store.init()?;
        assert_eq!(schema_version(&db)?, 1);
        assert_eq!(fs::read_to_string(&backup)?, "previous copy");
        let again = fs::read_dir(t.path())?
            .flatten()
            .find(|a| {
                a.file_name()
                    .to_string_lossy()
                    .starts_with("base.tasks.before-0.4-")
            })
            .unwrap();
        let old = Connection::open(again.path())?;
        assert!(has_revisions(&old)?);
        assert_eq!(schema_version(&old)?, 0);
        Ok(())
    }

    #[test]
    fn reject_symlinks_unknown_tables_and_future_formats() -> Result<()> {
        for ddl in [
            "CREATE TABLE revisions(id INTEGER)",
            "CREATE TABLE unrelated(x)",
            "PRAGMA user_version=90",
        ] {
            let tmp = tempdir()?;
            let store = Store::resolve(tmp.path().join("one").to_str())?;
            Connection::open(&store.path)?.execute_batch(ddl)?;
            let before = fs::read(&store.path)?;
            assert!(store.init().is_err());
            assert_eq!(fs::read(&store.path)?, before);
            assert!(!suffix(&store.path, ".before-0.4").exists());
            let other = Store::resolve(tmp.path().join("other").to_str())?;
            symlink(&store.path, &other.path)?;
            assert!(other.init().is_err());
            assert!(other.existing(false).is_err());
        }
        Ok(())
    }

    // policy: record.interrupted
    #[test]
    fn a_read_undoes_a_commit_that_was_cut_off() -> Result<()> {
        let t = tempdir()?;
        let store = Store::resolve(t.path().join("base").to_str())?;
        let project = Project::discover(t.path())?;
        store.enroll(&project, true)?;
        let mut db = store.init()?;
        let fill = "x".repeat(1000);
        for i in 0..200 {
            db.execute(
                "INSERT INTO session_links(project,source,updated,data) VALUES('p',?1,1,?2)",
                params![i, fill],
            )?;
        }
        // With no room in memory SQLite writes to the file before the commit, so
        // a copy of both files is what a kill leaves.
        db.execute_batch("PRAGMA cache_size=1; PRAGMA cache_spill=1;")?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute("UPDATE session_links SET data='cut off'", [])?;
        let killed = Store::resolve(t.path().join("killed").to_str())?;
        for end in ["-journal", ""] {
            fs::copy(suffix(&store.path, end), suffix(&killed.path, end))?;
        }
        drop(tx);
        let bare = killed.connection(false, COMMAND_WAIT)?;
        assert!(interrupted(&schema_version(&bare).unwrap_err()));
        let count = |db: &Connection| {
            db.query_row(
                "SELECT count(*) FROM session_links WHERE data='cut off'",
                [],
                |r| r.get::<_, i64>(0),
            )
        };
        assert_eq!(count(&killed.existing(false)?.unwrap())?, 0);
        killed.check(&project)?;
        Ok(())
    }

    // policy: identity.devices, identity.git-init
    #[test]
    fn device_renumbering_and_git_init_keep_the_project() -> Result<()> {
        // Remounts and reboots renumber devices on btrfs, LVM, NFS and containers.
        let t = tempdir()?;
        let store = Store::resolve(t.path().join("base").to_str())?;
        let project = Project::discover(t.path())?;
        store.enroll(&project, true)?;
        let db = store.init()?;
        let inode = fs::metadata(&project.root)?.ino();
        db.execute(
            "UPDATE projects SET identity=?1",
            [format!("dir:1:{inode}")],
        )?;
        store.check(&project)?;
        check_identity(&db, &project)?;
        store.enroll(&project, true)?;
        db.execute(
            "UPDATE projects SET identity=?1",
            [format!("dir:1:{}", inode + 1)],
        )?;
        assert!(store.check(&project).is_err());

        // Starting to use Git keeps the project. Replacing its history does not.
        store.enroll(&project, true)?;
        crate::project::tests::git(t.path(), &["init", "-q"]);
        let project = Project::discover(t.path())?;
        store.check(&project)?;
        store.enroll(&project, true)?;
        fs::rename(t.path().join(".git"), t.path().join("old"))?;
        crate::project::tests::git(t.path(), &["init", "-q"]);
        assert!(store.check(&Project::discover(t.path())?).is_err());
        Ok(())
    }

    // policy: identity.moved
    #[test]
    fn a_moved_project_needs_new_enrollment() -> Result<()> {
        let t = tempdir()?;
        let store = Store::resolve(t.path().join("base").to_str())?;
        let (old, new) = (t.path().join("old"), t.path().join("new"));
        fs::create_dir(&old)?;
        store.enroll(&Project::discover(&old)?, true)?;
        fs::rename(&old, &new)?;
        let moved = Project::discover(&new)?;
        assert!(store.check(&moved).is_err());
        store.enroll(&moved, true)?;
        store.check(&moved)
    }
}
