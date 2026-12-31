//! Opening, migrating and backing up the encrypted database.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use rusqlite::{limits::Limit, Connection, OpenFlags};
use zeroize::Zeroizing;

use crate::keys::{self, Key};
use crate::{s, R};

/// Append only. Never edit a migration that has shipped.
const MIGRATIONS: &[&str] = &[r#"
CREATE TABLE types (
  name        TEXT PRIMARY KEY,
  description TEXT NOT NULL DEFAULT '',
  spec        TEXT NOT NULL DEFAULT '{}',
  sensitivity TEXT NOT NULL DEFAULT 'normal' CHECK (sensitivity IN ('normal','private','sealed')),
  created_by  TEXT NOT NULL,
  created_at  TEXT NOT NULL
);
CREATE TABLE records (
  id          INTEGER PRIMARY KEY AUTOINCREMENT,
  type        TEXT NOT NULL REFERENCES types(name) ON UPDATE CASCADE,
  key         TEXT,
  title       TEXT NOT NULL,
  data        TEXT NOT NULL DEFAULT '{}',
  sensitivity TEXT NOT NULL CHECK (sensitivity IN ('normal','private','sealed')),
  status      TEXT NOT NULL CHECK (status IN ('active','pending','deleted')),
  pinned      INTEGER NOT NULL DEFAULT 0,
  origin      TEXT NOT NULL CHECK (origin IN ('stated','inferred','observed')),
  client      TEXT NOT NULL,
  occurred_at TEXT,
  proposes    INTEGER REFERENCES records(id) ON DELETE CASCADE,
  patch       TEXT,
  created_at  TEXT NOT NULL,
  updated_at  TEXT NOT NULL
);
CREATE UNIQUE INDEX records_key ON records(type, key) WHERE status = 'active' AND key IS NOT NULL;
CREATE INDEX records_type ON records(type, status, updated_at);
CREATE INDEX records_title ON records(type, title);
CREATE INDEX records_occurred ON records(status, occurred_at);
CREATE INDEX records_updated ON records(status, updated_at);
CREATE INDEX records_counts ON records(status, type, sensitivity, updated_at);
CREATE INDEX records_pinned ON records(id) WHERE pinned = 1;
CREATE INDEX records_proposes ON records(proposes) WHERE proposes IS NOT NULL;

-- Every leaf of every active record's JSON, so any field of any type can be
-- filtered, sorted and grouped through an index, with no migration.
CREATE TABLE fields (
  record_id INTEGER NOT NULL REFERENCES records(id) ON DELETE CASCADE,
  type      TEXT NOT NULL,
  path      TEXT NOT NULL,
  txt       TEXT NOT NULL,
  num       REAL,
  raw       TEXT
);
CREATE INDEX fields_record ON fields(record_id, path);
CREATE INDEX fields_txt ON fields(type, path, txt, record_id);
CREATE INDEX fields_num ON fields(type, path, num, record_id) WHERE num IS NOT NULL;
CREATE INDEX fields_path ON fields(path, txt);

CREATE TABLE tags (
  record_id INTEGER NOT NULL REFERENCES records(id) ON DELETE CASCADE,
  tag       TEXT NOT NULL,
  PRIMARY KEY (record_id, tag)
) WITHOUT ROWID;
CREATE INDEX tags_tag ON tags(tag, record_id);

CREATE TABLE links (
  from_id INTEGER NOT NULL REFERENCES records(id) ON DELETE CASCADE,
  to_id   INTEGER NOT NULL REFERENCES records(id) ON DELETE CASCADE,
  rel     TEXT NOT NULL,
  PRIMARY KEY (from_id, to_id, rel)
) WITHOUT ROWID;
CREATE INDEX links_to ON links(to_id);

CREATE TABLE revisions (
  id        INTEGER PRIMARY KEY,
  record_id INTEGER NOT NULL REFERENCES records(id) ON DELETE CASCADE,
  at        TEXT NOT NULL,
  client    TEXT NOT NULL,
  action    TEXT NOT NULL,
  snapshot  TEXT NOT NULL
);
CREATE INDEX revisions_record ON revisions(record_id, id);

CREATE TABLE clients (
  name          TEXT PRIMARY KEY,
  allow_private INTEGER NOT NULL DEFAULT 0
);

-- What was touched, never what it said.
CREATE TABLE audit (
  id     INTEGER PRIMARY KEY,
  at     TEXT NOT NULL,
  client TEXT NOT NULL,
  action TEXT NOT NULL,
  ids    TEXT NOT NULL
);
CREATE INDEX audit_at ON audit(at);

CREATE VIRTUAL TABLE records_fts USING fts5(
  title, tags, body, tokenize = 'porter unicode61 remove_diacritics 2'
);
"#];

pub const SCHEMA_VERSION: i64 = MIGRATIONS.len() as i64;
const KEEP_BACKUPS: usize = 14;

pub struct Vault {
    pub home: PathBuf,
}

impl Vault {
    pub fn locate() -> R<Self> {
        Ok(Self {
            home: keys::home_dir()?,
        })
    }
    pub fn db_path(&self) -> PathBuf {
        self.home.join("vault.db")
    }
    pub fn backup_dir(&self) -> PathBuf {
        self.home.join("backups")
    }

    /// Create the folder, key and database. Never replaces an existing vault or key.
    pub fn init(&self) -> R<bool> {
        if self.db_path().exists() {
            self.open()?;
            return Ok(false);
        }
        private_dir(&self.home)?;
        let key = match keys::load(&self.home)? {
            Some(k) => k,
            None => {
                let k = keys::generate()?;
                keys::save(&self.home, &k)?;
                k
            }
        };
        self.open_with(&key, true)?;
        Ok(true)
    }

    pub fn key(&self) -> R<Key> {
        keys::load(&self.home)?.ok_or_else(|| {
            "No vault key in the Keychain. Run `mevault init`, or `mevault recover` with your recovery code.".into()
        })
    }

    pub fn open(&self) -> R<Connection> {
        if !self.db_path().exists() {
            return Err("There is no vault yet. Run `mevault init` first.".into());
        }
        self.open_with(&self.key()?, false)
    }

    pub fn open_with(&self, key: &Key, create: bool) -> R<Connection> {
        if create {
            claim_private(&self.db_path())?;
        }
        let mut conn = connect(&self.db_path(), key, create)?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL; PRAGMA foreign_keys = ON;",
        )
        .map_err(s)?;
        // No ATTACH, so no statement can reach another file on this machine.
        conn.set_limit(Limit::SQLITE_LIMIT_ATTACHED, 0).map_err(s)?;
        migrate(&mut conn)?;
        Ok(conn)
    }

    /// Write an encrypted copy, check it opens, and drop the oldest copies.
    pub fn backup(&self, key: &Key) -> R<PathBuf> {
        private_dir(&self.backup_dir())?;
        let stamp = jiff::Timestamp::now().strftime("%Y%m%d-%H%M%S%.3f");
        let path = self
            .backup_dir()
            .join(format!("vault-{stamp}-{}.mvbak", std::process::id()));
        let tmp = path.with_extension("partial");
        {
            claim_private(&tmp)?;
            let conn = connect(&self.db_path(), key, false)?;
            let t = tmp.to_str().ok_or("backup path is not valid text")?;
            conn.execute("VACUUM INTO ?1", [t]).map_err(s)?;
        }
        private_file(&tmp)?;
        verify(&tmp, key)?;
        fs::rename(&tmp, &path).map_err(s)?;
        let mut all = self.backups()?;
        while all.len() > KEEP_BACKUPS {
            fs::remove_file(all.remove(0)).map_err(s)?;
        }
        Ok(path)
    }

    /// Oldest first.
    pub fn backups(&self) -> R<Vec<PathBuf>> {
        let Ok(dir) = fs::read_dir(self.backup_dir()) else {
            return Ok(vec![]);
        };
        let mut v: Vec<PathBuf> = dir
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "mvbak"))
            .collect();
        v.sort();
        Ok(v)
    }

    /// The daily backup. Agents that start together agree on one to do it.
    pub fn backup_if_due(&self, key: &Key) -> R<Option<PathBuf>> {
        private_dir(&self.backup_dir())?;
        let lock = fs::File::create(self.backup_dir().join(".lock")).map_err(s)?;
        private_file(&self.backup_dir().join(".lock"))?;
        if lock.try_lock().is_err() || !self.backup_due() {
            return Ok(None);
        }
        self.backup(key).map(Some)
    }

    pub fn backup_due(&self) -> bool {
        let Ok(all) = self.backups() else {
            return false;
        };
        let Some(last) = all.last() else { return true };
        let modified = fs::metadata(last)
            .and_then(|m| m.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH);
        modified.elapsed().unwrap_or_default() > Duration::from_secs(24 * 3600)
    }

    /// Erase the vault, its backups and the key. Removes only files mevault made,
    /// so anything else in the folder survives. The key goes only if it opens this
    /// vault, since it could belong to another one. Returns whether it was removed.
    pub fn destroy(&self) -> R<bool> {
        let key_is_ours = self.open().is_ok();
        let gone = |p: PathBuf| match fs::remove_file(&p) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                Err(format!("{}: {e}", p.display()))
            }
            _ => Ok(()),
        };
        for f in ["vault.db", "vault.db-wal", "vault.db-shm"] {
            gone(self.home.join(f))?;
        }
        if let Ok(dir) = fs::read_dir(self.backup_dir()) {
            for p in dir.flatten().map(|e| e.path()) {
                let name = p.file_name().unwrap_or_default().to_string_lossy();
                let ours = name.starts_with("vault-")
                    && (name.ends_with(".mvbak") || name.ends_with(".partial"));
                if ours || name == ".lock" {
                    gone(p)?;
                }
            }
        }
        if key_is_ours {
            keys::delete(&self.home)?;
        }
        // These fail, harmlessly, when something else is still inside.
        let _ = fs::remove_dir(self.backup_dir());
        let _ = fs::remove_dir(&self.home);
        Ok(key_is_ours)
    }

    /// Load a backup into the vault, after saving the current one aside. Uses
    /// SQLite's backup API, so agents with the vault open see it safely.
    pub fn restore(&self, from: &Path, key: &Key) -> R<Option<PathBuf>> {
        verify(from, key)?;
        private_dir(&self.home)?;
        let existed = self.db_path().exists();
        let saved = if existed {
            Some(self.backup(key)?)
        } else {
            None
        };
        {
            let src = connect(from, key, false)?;
            if !existed {
                claim_private(&self.db_path())?;
            }
            let mut dst = connect(&self.db_path(), key, !existed)?;
            let b = rusqlite::backup::Backup::new(&src, &mut dst).map_err(s)?;
            b.run_to_completion(256, Duration::from_millis(20), None)
                .map_err(s)?;
        }
        self.open_with(key, false)?;
        Ok(saved)
    }
}

fn connect(path: &Path, key: &Key, create: bool) -> R<Connection> {
    let mut flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    if create {
        flags |= OpenFlags::SQLITE_OPEN_CREATE;
    }
    let conn = Connection::open_with_flags(path, flags).map_err(s)?;
    let pragma = Zeroizing::new(format!("PRAGMA key = \"x'{}'\"", *keys::hex(key)));
    conn.execute_batch(&pragma).map_err(s)?;
    conn.busy_timeout(Duration::from_secs(10)).map_err(s)?;
    conn.execute_batch(
        "PRAGMA temp_store = MEMORY; PRAGMA cache_size = -2048; PRAGMA secure_delete = ON;",
    )
    .map_err(s)?;
    conn.query_row("SELECT count(*) FROM sqlite_master", [], |r| {
        r.get::<_, i64>(0)
    })
    .map_err(|_| {
        "The vault could not be unlocked: wrong key, or the file is damaged.".to_string()
    })?;
    Ok(conn)
}

fn verify(path: &Path, key: &Key) -> R<()> {
    let conn = connect(path, key, false)?;
    let ok: String = conn
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .map_err(s)?;
    let v: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .map_err(s)?;
    if ok != "ok" || v < 1 || v > SCHEMA_VERSION {
        return Err(format!(
            "{} is not a usable mevault backup.",
            path.display()
        ));
    }
    Ok(())
}

fn migrate(conn: &mut Connection) -> R<()> {
    let version = |c: &Connection| c.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0));
    let v = version(conn).map_err(s)?;
    if v > SCHEMA_VERSION {
        return Err(
            "This vault was written by a newer mevault. Rebuild and reinstall mevault.".into(),
        );
    }
    if v == SCHEMA_VERSION {
        return Ok(());
    }
    let tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(s)?;
    // Another process may have migrated while this one waited for the lock.
    let v = version(&tx).map_err(s)?;
    for (i, sql) in MIGRATIONS.iter().enumerate().skip(v as usize) {
        tx.execute_batch(sql).map_err(s)?;
        tx.pragma_update(None, "user_version", (i + 1) as i64)
            .map_err(s)?;
    }
    if v == 0 {
        crate::types::seed(&tx)?;
    }
    tx.commit().map_err(s)
}

/// Create the file owner-only before SQLite opens it: the -wal and -shm files
/// copy its permissions.
fn claim_private(p: &Path) -> R<()> {
    use std::os::unix::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(p)
        .map_err(s)?;
    private_file(p)
}

pub fn private_dir(p: &Path) -> R<()> {
    fs::create_dir_all(p).map_err(s)?;
    fs::set_permissions(p, fs::Permissions::from_mode(0o700)).map_err(s)
}

pub fn private_file(p: &Path) -> R<()> {
    fs::set_permissions(p, fs::Permissions::from_mode(0o600)).map_err(s)
}
