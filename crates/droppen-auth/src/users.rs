//! The account store: `<instance>/state.db`'s `users` table, mirrored to
//! `<instance>/users.json`.
//!
//! **Per-instance.** Two instances on one machine — a server for the machine's
//! owner and one handed to somebody else — must not share a door: with one
//! account set, the `user add` that puts a password on the second server puts
//! the owner's server behind it too, and the two can never have different
//! logins. Be exact about what that buys. Both servers run as the same
//! operating-system user, so either account can still read every file the
//! other can: this is **not** a sandbox and nothing here should ever be sold as
//! one — isolation needs two Unix accounts or two machines. What it buys is two
//! people, two passwords, either one revocable without touching the other, and
//! a server whose door is closed by *its own* operator.
//!
//! Sessions — the *tokens* — are per-instance too; see [`super::sessions`].
//!
//! Passwords are stored as argon2id PHC strings. The cost parameters are named
//! below rather than taken from `Params::DEFAULT`, because a login has to tell a
//! hash made at cheaper parameters from one made at these and re-hash on the way
//! past; a moving default would make that comparison meaningless.
//!
//! # The table is the store
//!
//! In [`droppen_instance::db`], at `<instance>/state.db` — the same database the runs, the
//! layouts and the schedule are in, so an account and this instance's state are
//! one file and one `fsync`. `remote-hand-server user add` runs **while a server
//! is up**, deliberately (see [`super::cli`]), and takes no lock the server
//! respects. Two processes cannot be serialised by a mutex private to each of
//! them; they can by SQLite's `busy_timeout` and a transaction. A file both
//! read-modify-wrote would let whoever renames last drop the other's edit
//! without a word — a password change that silently did not happen.
//!
//! # What an instance starts with
//!
//! Only its own accounts. It does **not** inherit the machine-wide set builds
//! before 0.2.37 kept (`<config>/state.db`'s `users` table, and
//! `<config>/users.json` beside it): an install that ran 0.2.37 or later has
//! already copied it into its instance, and one older than that is below the
//! 0.2.125 upgrade floor. Such an install, or a new instance, starts with no user
//! account and is in its setup state until the first one exists
//! ([`super::setup`]). That is fail-closed, not authentication off: no API route
//! opens, and the ways in are `droppen user add`, `droppen open` or the setup
//! code.
//!
//! Nothing here reads, writes or deletes the machine-wide set: the schema is
//! additive-only, it is the user's data, and it is a manual recovery source.
//! Every release up to 0.2.133 still seeds from it, so the supervisor's `.prev`
//! does too, but only into an instance without [`SEED_MARKER`]. The accepted
//! cost: an account revoked on an instance stays in that set, so such a build
//! can put it back into an instance whose marker was lost with its `state.db`;
//! with nothing to seed, that instance would be in its setup state instead.
//!
//! # App-internal accounts
//!
//! The Droppen desktop app signs its own window in with an account it makes
//! with a random password ([`UsersStore::add_app`]). That account is marked
//! app-internal, in the stamps payload beside the row, and is not a *user*
//! account: [`UsersStore::has_users`] does not count it, so it does not end the
//! setup state, and a person on that device can still open the page as its
//! owner (`remote-hand-server open`) or make the first account of their own. A
//! binary that predates the mark reads the row and not the mark, and takes it
//! for an ordinary account: the fail-closed direction.
//!
//! # Why this store, alone, still writes a JSON file
//!
//! The mirror is a **second opinion**, and [`UsersStore::has_users`] and
//! [`UsersStore::is_empty`] are its only readers after the one-time import.
//! Everywhere else in this server an empty table means an empty store. Here it
//! means *authentication is switched off*, on a server that may be published to
//! the internet through a tunnel, and the two things that could empty it — a
//! database set aside as corrupt, a restore that brought back the wrong file —
//! both look exactly like
//! "the operator has not configured any accounts yet". So a table that says
//! nobody is on file is believed only when `users.json` agrees. Other stores have
//! no JSON mirror; do not drop this one to match them.
//!
//! It is written on `user add`, `user passwd` and `user rm` — a handful of times
//! in a machine's life — plus once more when the store finds accounts in the
//! database and no file, so the second opinion survives somebody deleting it. A
//! failure to write it is logged rather than returned: the account exists
//! either way, and refusing the operation would not put the file back.
//!
//! The failure this buys is a lockout rather than an exposure: an account in the
//! file with no row behind it keeps the door shut and says so loudly.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use argon2::password_hash::rand_core::OsRng;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::{Algorithm, Argon2, Params, Version};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};

use droppen_instance::db::{self, Db};
use droppen_instance::paths::Paths;
use droppen_base::time::iso8601;

/// Memory cost, in KiB. 64 MiB — the OWASP baseline for argon2id at `t=3`.
pub const MEMORY_KIB: u32 = 65536;
/// Time cost (passes).
pub const TIME_COST: u32 = 3;
/// Lanes. One: the verify already runs on a blocking thread and is serialized
/// against every other verify, so extra lanes buy latency at the cost of cores
/// this server would rather spend on the CLIs it drives.
pub const PARALLELISM: u32 = 1;

/// Shortest accepted password, in **code points** rather than bytes, so a
/// passphrase in a non-Latin script is not held to a stricter rule than the same
/// number of ASCII characters would be.
pub const MIN_PASSWORD_CHARS: usize = 12;
/// Longest accepted password, in bytes. argon2 has no practical input limit; this
/// is only here so an accidental paste of a file cannot become a hashing job.
pub const MAX_PASSWORD_BYTES: usize = 256;
/// Longest accepted user name.
pub const MAX_USERNAME: usize = 32;

/// The name this store's own JSON file goes by in `kv`'s record of what has
/// already been drained. Also the scope its rows are staged in on the way
/// through; see [`UsersStore::ensure_imported`].
const IMPORT_MARKER: &str = "users.json";

/// The marker of the machine-wide *seed*: written — once, with no rows — the
/// first time an instance's store is opened, though this store never seeds.
///
/// A binary that still seeds (the supervisor's `.prev`, or an image-baked
/// build) copies the machine-wide accounts into any instance that lacks this
/// marker; with it, an instance that deliberately started without them stays
/// that way. Not a path, so it cannot be confused with one: nothing is drained
/// from a file called this.
const SEED_MARKER: &str = "machine-wide-users";

/// Where the two ISO stamps live, keyed by user name.
///
/// `users` is `(name, hash, created_at)` and [`droppen_instance::db::SCHEMA`] is
/// append-only, so `updatedAt` — a *password* event, not a creation one — has no
/// column to go in and never will have one that this build could rely on. It
/// goes in `kv` beside the row, written in the same transaction, which is the
/// column-versus-payload split the schema note draws rather than a workaround:
/// the column is the part a query could ever want, the payload is the meaning.
/// Verbatim rather than derived from the column, because these two strings are
/// what `user list` prints and what `GET /api/auth/users` returns, and a
/// round-trip through whole seconds would move a time somebody had read.
const STAMPS_SCOPE: &str = "users";

/// Passwords that pass the length rule and are still the first thing anyone
/// guesses. Not a dictionary — a dictionary belongs in a separate data file and
/// would still be a rounding error against a real cracking list. What this stops
/// is the specific failure of a twelve-character rule being satisfied by
/// `123456789012`, which is the shape a hurried person reaches for.
const WORST_PASSWORDS: &[&str] = &[
    "123456789012",
    "1234567890123",
    "123456789abc",
    "111111111111",
    "000000000000",
    "121212121212",
    "123123123123",
    "abcdefghijkl",
    "qwertyuiopas",
    "qwertyuiop12",
    "1qaz2wsx3edc",
    "qazwsxedcrfv",
    "zaq12wsxcde3",
    "password1234",
    "passwordpassword",
    "administrator",
    "adminadmin12",
    "letmein12345",
    "iloveyou1234",
    "welcome12345",
    "changeme1234",
    "monkey123456",
    "dragon123456",
    "sunshine1234",
    "football1234",
    "trustno112345",
    "remotehand123",
];

/// A pre-computed argon2id hash of a value nobody knows, at this build's cost
/// parameters.
///
/// Verified against when the named user does not exist or is locked out, so that
/// all three refusals — no such user, wrong password, locked — cost one argon2
/// verification and take the same wall-clock time. A `OnceLock` that hashed
/// something on first use would make the *first* refusal of a process visibly
/// cheaper than the rest, which is the leak this exists to close, so the string
/// is a constant. `the_fake_hash_is_a_usable_phc_string_at_current_cost` pins
/// that it still parses and still matches the parameters above.
const FAKE_PHC: &str = "$argon2id$v=19$m=65536,t=3,p=1$c2FsdHNhbHRzYWx0c2FsdA$P4RJDPnCPDrQCJDPZLYYBI6WVOsBSTiUAJgYqe4rTGw";

/// Why a user operation was refused.
#[derive(Debug, thiserror::Error)]
pub enum UserError {
    /// The name or the password does not meet the rules.
    #[error("{0}")]
    Invalid(String),
    /// No user by that name.
    #[error("no such user: {0}")]
    NotFound(String),
    /// A user by that name is already on file.
    #[error("user already exists: {0}")]
    Duplicate(String),
    /// The store could not be read or written.
    #[error("{0}")]
    Io(String),
}

/// One account, as it sits on disk.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredUser {
    /// The login name; unique, and always already lower-case (see [`valid_name`]).
    pub name: String,
    /// The argon2id PHC string. Never leaves this module.
    pub password_phc: String,
    /// When the account was created, ISO-8601.
    pub created_at: String,
    /// When the password was last changed, ISO-8601.
    pub updated_at: String,
    /// An app-internal account (see [`UsersStore::add_app`]). Absent — false —
    /// in every file an earlier build wrote.
    #[serde(default, skip_serializing_if = "is_false")]
    pub app: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// `users.json` as a whole.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsersFile {
    /// Every account, in the order they were created.
    #[serde(default)]
    pub users: Vec<StoredUser>,
}

/// One account, with nothing secret in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserSummary {
    /// The login name.
    pub name: String,
    /// When the account was created, ISO-8601.
    pub created_at: String,
    /// When the password was last changed, ISO-8601.
    pub updated_at: String,
    /// Whether it is an app-internal account ([`UsersStore::add_app`]).
    pub app: bool,
}

/// The two stamps that have no column of their own; see [`STAMPS_SCOPE`] —
/// and, beside them, the one fact about an account that is not a time: whether
/// it is app-internal. In the payload rather than a column for the same reason
/// the stamps are: the schema is append-only, and nothing ever selects on it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Stamps {
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    updated_at: String,
    #[serde(default, skip_serializing_if = "is_false")]
    app: bool,
}

/// The account store, owning its database handle and its two locks.
///
/// Two `Mutex`es with different jobs. `write_lock` keeps the *mirror* honest
/// (the transaction already makes each change atomic, against the CLI's process
/// as well as this one): the mirror is a whole-file rewrite of everything, so
/// two writers that commit in one order and then mirror in the other would leave
/// `users.json` describing neither. It is held across the commit and the copy.
/// `verify_lock` serializes *hashing*: each argon2id verification allocates 64
/// MiB, so N concurrent logins would allocate N × 64 MiB. Holding it across the
/// hash caps that at one, and doubles as the crudest possible rate limit — a
/// caller cannot make the server hash faster than it hashes.
pub struct UsersStore {
    path: PathBuf,
    db: Arc<Db>,
    /// The import below runs once per process at most; the marker it leaves in
    /// the database makes it once per *instance*, which is the half that
    /// matters.
    imported: std::sync::Once,
    write_lock: tokio::sync::Mutex<()>,
    verify_lock: tokio::sync::Mutex<()>,
    /// Bumped whenever an account is added or removed in this process so
    /// [`super::Auth::watch_login`] closes sockets whose identity stopped
    /// standing (such as the local owner once the first account exists) right
    /// away.
    changes: tokio::sync::watch::Sender<u64>,
}

/// What a login attempt found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// The password matched.
    Ok,
    /// It did not, or there is no such user. The caller must not tell them apart.
    No,
}

impl UsersStore {
    /// This instance's store: `<instance>/users.json` over `<instance>/state.db`.
    ///
    /// The server and the CLI both build one of these, which is what makes
    /// `user add --instance bob` and the server running instance `bob` the same
    /// account set.
    pub fn new(paths: &Paths) -> Self {
        Self::over(paths.instance_dir().join("users.json"), paths.instance_db())
    }

    /// A store over an explicit path.
    ///
    /// The database is the one beside the file, so this names an instance's
    /// store by pointing at `<instance>/users.json`, and the machine-wide store
    /// builds before 0.2.37 kept by pointing at `<config>/users.json`. Nothing is
    /// inherited either way: a store holds only the accounts in its own
    /// database.
    ///
    /// The CLI opening a file the server has open is left to SQLite, the only
    /// thing that can arbitrate it.
    pub fn at(path: PathBuf) -> Self {
        let db = path.parent().unwrap_or_else(|| Path::new(".")).join("state.db");
        Self::over(path, db)
    }

    fn over(path: PathBuf, db: PathBuf) -> Self {
        let (changes, _) = tokio::sync::watch::channel(0);
        Self {
            path,
            db: db::at(db),
            imported: std::sync::Once::new(),
            write_lock: tokio::sync::Mutex::new(()),
            verify_lock: tokio::sync::Mutex::new(()),
            changes,
        }
    }

    /// Receive a wakeup whenever this process adds or removes an account.
    pub(crate) fn subscribe_changes(&self) -> tokio::sync::watch::Receiver<u64> {
        self.changes.subscribe()
    }

    fn notify_change(&self) {
        self.changes.send_modify(|n| *n = n.wrapping_add(1));
    }

    /// Where the mirror of the store lives. Still the file everything outside
    /// this module names the store by, including the CLI's own output.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Fill this instance's table, once ever, before the first read: from the
    /// file beside it.
    ///
    /// Two hops rather than one, because [`Db::import_once`] writes rows into
    /// `kv` and these rows belong in `users`. The first hop is the one that must
    /// not happen twice — it is the one that could import over an edit somebody
    /// has since made — and it is marked in the same transaction as the rows it
    /// writes. The second is a plain `INSERT OR IGNORE` and a `DELETE` in one
    /// transaction, so it is idempotent: a crash between the two hops leaves
    /// rows staged rather than lost, and the next boot finishes the job.
    ///
    /// What is left at the end is the mirror, when there are accounts and no
    /// file holding them — see the comment there for the failure that closes.
    fn ensure_imported(&self) {
        self.imported.call_once(|| {
            let path = self.path.clone();
            self.db.import_once(IMPORT_MARKER, || staged_from_json(&path));
            self.db.drain_staged_users(IMPORT_MARKER);

            // "Considered, nothing to copy": see [`SEED_MARKER`].
            self.db.import_once(SEED_MARKER, || Vec::new());

            // Accounts in the table and no file beside them is the one shape
            // that reads as "this server has no accounts" — an open API — if
            // the database is ever set aside as corrupt. An instance whose
            // mirror somebody deleted is exactly that shape, so the condition is
            // the shape rather than the cause. Written here rather than awaited,
            // because this runs inside a `Once` on the first read and `rows`
            // deliberately does not re-enter it.
            let rows = self.rows();
            if !rows.users.is_empty() && !self.path.exists() {
                write_mirror(&self.path, &rows);
            }
        });
    }

    /// Whether this instance has no accounts at all, app-internal ones
    /// included. The guard asks [`UsersStore::has_users`] instead; this is for
    /// the CLI's bookkeeping.
    ///
    /// The one read in this file that does not trust the database on its own.
    /// "No accounts" is not an ordinary answer here — it switches authentication
    /// off on a server published to the internet — so when the database says
    /// nobody is on file the mirror gets a vote too, and an account in the file
    /// with no row behind it keeps the door shut while somebody works out why.
    /// It cannot fire in the ordinary course of events: the import puts every
    /// user in the file into the table, and every write updates both. A file
    /// that does not parse still reads as no accounts: this module's deliberate
    /// fail-open.
    pub async fn is_empty(&self) -> bool {
        if self.count() > 0 {
            return false;
        }
        let mirrored = read_mirror(&self.path).users.len();
        if mirrored > 0 {
            tracing::error!(
                path = %self.path.display(),
                database = %self.db.path().display(),
                accounts_in_the_file = mirrored,
                "the accounts file has accounts the state database does not; keeping authentication on rather than opening the API"
            );
            return false;
        }
        true
    }

    /// Whether a user by this name is on file.
    pub async fn exists(&self, name: &str) -> bool {
        self.ensure_imported();
        self.db
            .read(|conn| {
                conn.query_row("SELECT 1 FROM users WHERE name = ?1", (name,), |row| row.get::<_, i64>(0))
                    .optional()
            })
            .unwrap_or(None)
            .is_some()
    }

    /// Every account, newest last, with nothing secret in it.
    pub async fn list(&self) -> Vec<UserSummary> {
        self.snapshot()
            .users
            .into_iter()
            .map(|user| UserSummary {
                name: user.name,
                created_at: user.created_at,
                updated_at: user.updated_at,
                app: user.app,
            })
            .collect()
    }

    /// How many accounts there are, and zero when the question cannot be asked.
    fn count(&self) -> i64 {
        self.ensure_imported();
        self.db
            .read(|conn| conn.query_row("SELECT count(*) FROM users", [], |row| row.get::<_, i64>(0)))
            .unwrap_or_else(|error| {
                tracing::error!(database = %self.db.path().display(), %error, "cannot count the accounts");
                0
            })
    }

    /// Every row, in the order the file kept them.
    ///
    /// `ORDER BY rowid`, because the JSON this mirrors is a list in creation
    /// order, [`UsersStore::list`] promises "newest last", and a rowid is the
    /// insertion order. An `UPDATE` keeps its rowid, which is what leaves a
    /// password change where it was in the list.
    fn snapshot(&self) -> UsersFile {
        self.ensure_imported();
        self.rows()
    }

    /// [`UsersStore::snapshot`] without the import, for the one caller that is
    /// *inside* the import: [`UsersStore::ensure_imported`] mirrors what the
    /// database holds, and a `std::sync::Once` re-entered from its own closure
    /// deadlocks.
    fn rows(&self) -> UsersFile {
        let users = self
            .db
            .read(|conn| {
                let mut statement = conn.prepare(
                    "SELECT u.name, u.hash, u.created_at, k.value
                       FROM users u
                       LEFT JOIN kv k ON k.scope = ?1 AND k.key = u.name
                      ORDER BY u.rowid",
                )?;
                let rows = statement.query_map((STAMPS_SCOPE,), |row| {
                    Ok(user_from_row(row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
                })?;
                Ok(rows.filter_map(Result::ok).collect::<Vec<_>>())
            })
            .unwrap_or_else(|error| {
                tracing::error!(database = %self.db.path().display(), %error, "cannot read the accounts out of the state database");
                Vec::new()
            });
        UsersFile { users }
    }

    /// Write `users.json` from what the database now says, and carry on if it
    /// cannot be written.
    ///
    /// Called with `write_lock` held, always after the commit and never before:
    /// a mirror written first would describe a change that then failed. On a
    /// blocking thread, because the write itself is synchronous — the repair
    /// path in [`UsersStore::ensure_imported`] has no `await` available and one
    /// implementation of the `0600` rule is worth a `spawn_blocking` here.
    async fn mirror(&self) {
        let file = self.snapshot();
        let path = self.path.clone();
        if let Err(error) = tokio::task::spawn_blocking(move || write_mirror(&path, &file)).await {
            tracing::warn!(%error, "users.json mirror task failed");
        }
    }

    /// Create an account.
    ///
    /// The name is the primary key, so "already exists" is not a check followed
    /// by an insert — it *is* the insert: two `user add`s of one name in two
    /// processes produce one account and one refusal, never two accounts of
    /// which one vanishes.
    pub async fn add(&self, name: &str, password: &str) -> Result<(), UserError> {
        self.add_kind(name, password, false).await
    }

    /// Create an **app-internal** account: the Droppen desktop app's own login
    /// to the server it runs, with a random password nobody is shown.
    ///
    /// It logs in like any account, and is not a *user* account: it does not
    /// count towards [`UsersStore::has_users`] — so it does not end the setup
    /// state — `user list` leaves it out, its password is not changed through
    /// the API, and it is nobody's way to other devices on its own
    /// (`cloud`).
    pub async fn add_app(&self, name: &str, password: &str) -> Result<(), UserError> {
        self.add_kind(name, password, true).await
    }

    /// Hold every write to the store until the guard goes: for a test that
    /// needs a request caught between its check and its write.
    #[cfg(any(test, feature = "test-support"))]
    pub async fn hold_writes(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.write_lock.lock().await
    }

    async fn add_kind(&self, name: &str, password: &str, app: bool) -> Result<(), UserError> {
        let name = check_name(name)?;
        check_password(&name, password)?;
        let phc = hash_password(password)?;
        let _guard = self.write_lock.lock().await;
        self.ensure_imported();
        let now = iso8601(SystemTime::now());
        let stamps = Stamps {
            created_at: now.clone(),
            updated_at: now,
            app,
        };
        self.db
            .write(|tx| {
                let inserted = tx.execute(
                    "INSERT OR IGNORE INTO users (name, hash, created_at) VALUES (?1, ?2, ?3)",
                    (&name, &phc, epoch_seconds(&stamps.created_at)),
                )?;
                if inserted == 0 {
                    return Ok(Err(UserError::Duplicate(name.clone())));
                }
                tx.write_user_stamps(&name, &stamps)?;
                Ok(Ok(()))
            })
            .map_err(store_error)??;
        self.mirror().await;
        self.notify_change();
        Ok(())
    }

    /// Replace an account's password.
    pub async fn set_password(&self, name: &str, password: &str) -> Result<(), UserError> {
        let name = check_name(name)?;
        check_password(&name, password)?;
        let phc = hash_password(password)?;
        let _guard = self.write_lock.lock().await;
        self.ensure_imported();
        let now = iso8601(SystemTime::now());
        self.db
            .write(|tx| {
                let existing: Option<String> = tx
                    .query_row("SELECT value FROM kv WHERE scope = ?1 AND key = ?2", (STAMPS_SCOPE, &name), |row| {
                        row.get(0)
                    })
                    .optional()?;
                if tx.execute("UPDATE users SET hash = ?2 WHERE name = ?1", (&name, &phc))? == 0 {
                    return Ok(Err(UserError::NotFound(name.clone())));
                }
                let mut stamps = existing.and_then(|raw| serde_json::from_str::<Stamps>(&raw).ok()).unwrap_or_default();
                // A row whose stamps went missing is not a new account: it keeps
                // whatever creation time it has, and only acquires today's if
                // there is nothing at all to keep.
                if stamps.created_at.is_empty() {
                    stamps.created_at = now.clone();
                }
                stamps.updated_at = now.clone();
                tx.write_user_stamps(&name, &stamps)?;
                Ok(Ok(()))
            })
            .map_err(store_error)??;
        self.mirror().await;
        self.notify_change();
        Ok(())
    }

    /// Make an existing account app-internal ([`UsersStore::add_app`]),
    /// password and all.
    ///
    /// For an install whose desktop-app login is an ordinary account, made by a
    /// build without the mark: the app marks it on its next start, and the
    /// instance is left with the user accounts it really has.
    pub async fn mark_app(&self, name: &str) -> Result<(), UserError> {
        let name = check_name(name)?;
        let _guard = self.write_lock.lock().await;
        self.ensure_imported();
        self.db
            .write(|tx| {
                let exists: Option<i64> = tx
                    .query_row("SELECT 1 FROM users WHERE name = ?1", (&name,), |row| row.get(0))
                    .optional()?;
                if exists.is_none() {
                    return Ok(Err(UserError::NotFound(name.clone())));
                }
                let existing: Option<String> = tx
                    .query_row("SELECT value FROM kv WHERE scope = ?1 AND key = ?2", (STAMPS_SCOPE, &name), |row| {
                        row.get(0)
                    })
                    .optional()?;
                let mut stamps = existing.and_then(|raw| serde_json::from_str::<Stamps>(&raw).ok()).unwrap_or_default();
                stamps.app = true;
                tx.write_user_stamps(&name, &stamps)?;
                Ok(Ok(()))
            })
            .map_err(store_error)??;
        self.mirror().await;
        self.notify_change();
        Ok(())
    }

    /// Whether the account by this name is app-internal.
    pub async fn is_app(&self, name: &str) -> bool {
        self.snapshot().users.iter().any(|user| user.name == name && user.app)
    }

    /// Whether this instance has at least one **user** account — one that is
    /// not app-internal. With none the instance is in its setup state
    /// ([`super::Auth::setup_pending`]), and a local-owner session is valid
    /// ([`super::Auth::still_valid`]).
    ///
    /// The second-opinion rule of [`UsersStore::is_empty`] holds here too: the
    /// database saying "none" is believed only when the mirror agrees, so a
    /// state database set aside as corrupt keeps the door shut rather than
    /// opening it. A row whose payload is missing or unreadable counts as a
    /// user account — the direction an error is allowed to point in.
    pub async fn has_users(&self) -> bool {
        if self.snapshot().users.iter().any(|user| !user.app) {
            return true;
        }
        let mirrored = read_mirror(&self.path).users.iter().filter(|user| !user.app).count();
        if mirrored > 0 {
            tracing::error!(
                path = %self.path.display(),
                database = %self.db.path().display(),
                accounts_in_the_file = mirrored,
                "the accounts file has accounts the state database does not; keeping authentication on rather than opening the API"
            );
            return true;
        }
        false
    }

    /// Delete an account, from this instance.
    ///
    /// Its live sessions on this instance die with it: every token check
    /// re-confirms that the name is still on file, so a removed user cannot be
    /// resurrected by a token that was minted before the removal. Another
    /// instance's account of the same name is a different account and is not
    /// touched — that is what per-instance means, and why [`super::cli`]
    /// revokes this instance's sessions only.
    ///
    /// It does not reach the machine-wide set on disk either; see the module
    /// note on what a build that still seeds can put back.
    pub async fn remove(&self, name: &str) -> Result<(), UserError> {
        let name = check_name(name)?;
        let _guard = self.write_lock.lock().await;
        self.ensure_imported();
        self.db
            .write(|tx| {
                if tx.execute("DELETE FROM users WHERE name = ?1", (&name,))? == 0 {
                    return Ok(Err(UserError::NotFound(name.clone())));
                }
                droppen_instance::db::kv_remove_in(tx, STAMPS_SCOPE, &name)?;
                Ok(Ok(()))
            })
            .map_err(store_error)??;
        self.mirror().await;
        self.notify_change();
        Ok(())
    }

    /// Check a password, in constant *shape*: an unknown name costs one argon2id
    /// verification against [`FAKE_PHC`], exactly as a wrong password costs one
    /// against the real hash.
    ///
    /// A match whose stored hash is weaker than this build's parameters is
    /// re-hashed on the way past — the one moment the plaintext is in hand.
    pub async fn verify(&self, name: &str, password: &str) -> Verdict {
        let stored = self.hash_of(name);
        let phc = stored.clone().unwrap_or_else(|| FAKE_PHC.to_string());
        let matched = self.verify_hash(phc.clone(), password.to_string()).await;
        // `stored.is_none()` is checked *after* the hash, not instead of it.
        if stored.is_none() || !matched {
            return Verdict::No;
        }
        if needs_rehash(&phc) {
            if let Err(error) = self.set_password(name, password).await {
                tracing::warn!(%error, user = name, "could not re-hash a password at the current cost");
            }
        }
        Verdict::Ok
    }

    /// Burn one argon2id verification without there being anything to verify.
    ///
    /// The lockout path calls this: a locked account must not answer faster than
    /// an unlocked one, or the lockout itself becomes an oracle for which names
    /// exist.
    pub async fn burn_a_verification(&self) {
        let _ = self.verify_hash(FAKE_PHC.to_string(), String::new()).await;
    }

    /// One hash, on a blocking thread, one at a time.
    async fn verify_hash(&self, phc: String, password: String) -> bool {
        let _guard = self.verify_lock.lock().await;
        tokio::task::spawn_blocking(move || verify_sync(&phc, &password)).await.unwrap_or(false)
    }

    /// The stored PHC string for a name, whatever state it is in.
    ///
    /// Deliberately *not* filtered: a row whose hash is unparseable is returned
    /// as it stands, fails to verify like any wrong password, and — the point —
    /// still counts as an account. Dropping it as an unusable row would be the
    /// tolerant thing to do anywhere else and is the wrong thing here, because
    /// dropping the last one turns authentication off.
    fn hash_of(&self, name: &str) -> Option<String> {
        self.ensure_imported();
        self.db
            .read(|conn| {
                conn.query_row("SELECT hash FROM users WHERE name = ?1", (name,), |row| row.get::<_, String>(0))
                    .optional()
            })
            .unwrap_or(None)
    }
}

fn store_error(error: rusqlite::Error) -> UserError {
    UserError::Io(error.to_string())
}

/// The `created_at` column's value for an ISO stamp.
///
/// Seconds, matching the `unixepoch()` the column defaults to. Nothing selects
/// on it — the payload beside it is what the API reads back — so a stamp that
/// will not parse falls back to now rather than dropping an account, which is
/// the one outcome this file must never produce.
fn epoch_seconds(stamp: &str) -> i64 {
    droppen_base::time::parse_iso_ms(stamp)
        .map(|millis| millis / 1_000)
        .unwrap_or_else(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|since| since.as_secs() as i64)
                .unwrap_or_default()
        })
}

/// The stamps payload, written beside a `users` row in the same transaction.
trait UserStampsExt {
    fn write_user_stamps(&self, name: &str, stamps: &Stamps) -> rusqlite::Result<()>;
}

impl UserStampsExt for rusqlite::Transaction<'_> {
    fn write_user_stamps(&self, name: &str, stamps: &Stamps) -> rusqlite::Result<()> {
        let value = serde_json::to_string(stamps).unwrap_or_else(|_| "{}".to_string());
        droppen_instance::db::kv_set_in(self, STAMPS_SCOPE, name, &value)
    }
}

/// One row, plus whatever of its payload survived, as the file's shape.
///
/// A missing or unreadable payload is not a missing account: both stamps fall
/// back to the column, which is a second's worth of the truth rather than none
/// of it.
fn user_from_row(name: String, hash: String, created_at: i64, payload: Option<String>) -> StoredUser {
    let stamps = payload.and_then(|raw| serde_json::from_str::<Stamps>(&raw).ok()).unwrap_or_default();
    let from_column = || iso8601(UNIX_EPOCH + Duration::from_secs(created_at.max(0) as u64));
    let created = if stamps.created_at.is_empty() {
        from_column()
    } else {
        stamps.created_at
    };
    let updated = if stamps.updated_at.is_empty() {
        created.clone()
    } else {
        stamps.updated_at
    };
    StoredUser {
        name,
        password_phc: hash,
        created_at: created,
        updated_at: updated,
        app: stamps.app,
    }
}

/// Read a mirror — this instance's, usually — tolerating everything.
///
/// Synchronous because every caller is: the import runs once inside a `Once`,
/// and [`UsersStore::is_empty`]'s safety net only reaches the file when the
/// database has already said there is nothing — on the overwhelmingly common
/// path that is one failed `open` of a file that is not there.
fn read_mirror(path: &Path) -> UsersFile {
    match std::fs::read_to_string(path) {
        Ok(raw) => serde_json::from_str::<UsersFile>(&raw).unwrap_or_default(),
        Err(_) => UsersFile::default(),
    }
}

/// The rows [`Db::import_once`] stages, keyed by name.
fn staged_from_json(path: &Path) -> Vec<(String, String)> {
    read_mirror(path)
        .users
        .into_iter()
        .filter(|user| !user.name.is_empty())
        .filter_map(|user| Some((user.name.clone(), serde_json::to_string(&user).ok()?)))
        .collect()
}

/// Write the mirror `0600`, through a tmp file, and carry on if it cannot be
/// written.
///
/// Synchronous: [`UsersStore::mirror`] hands it to a blocking thread and the
/// repair in [`UsersStore::ensure_imported`] calls it where there is no `await`.
fn write_mirror(path: &Path, file: &UsersFile) {
    if let Some(dir) = path.parent() {
        if let Err(error) = std::fs::create_dir_all(dir) {
            tracing::error!(path = %dir.display(), %error, "cannot make the directory the accounts file lives in");
            return;
        }
    }
    let value = serde_json::to_value(file).unwrap_or(serde_json::Value::Null);
    if let Err(error) = super::write_json_private(path, &value) {
        tracing::error!(
            path = %path.display(),
            %error,
            "cannot mirror the accounts to JSON; a state database lost after this would read as an instance with no accounts and open its API"
        );
    }
}

/// The accounts' one-time import out of `kv` into `users`.
trait DrainStagedUsersExt {
    fn drain_staged_users(&self, scope: &str) -> usize;
}

impl DrainStagedUsersExt for Db {
    /// Move whatever is staged into `users`, and forget it was ever staged.
    ///
    /// `INSERT OR IGNORE` rather than `REPLACE`, for [`Db::import_once`]'s
    /// reason: a row that is already there was written by this build and is
    /// newer than a file this build has never read from twice — a crash
    /// between staging and draining must not let the older copy overwrite an
    /// edit made since. Ordered by creation stamp because `kv` hands rows back
    /// by key — alphabetically by name — and the order the rowids are handed
    /// out in is the order the list will come back in for ever after.
    ///
    /// Answers with how many accounts it moved, which is zero on every boot
    /// after the first.
    fn drain_staged_users(&self, scope: &str) -> usize {
        let staged: Vec<String> = self
            .read(|conn| {
                let mut statement = conn.prepare("SELECT value FROM kv WHERE scope = ?1")?;
                let rows = statement.query_map((scope,), |row| row.get::<_, String>(0))?;
                Ok(rows.filter_map(Result::ok).collect())
            })
            .unwrap_or_default();
        if staged.is_empty() {
            return 0;
        }
        let mut users: Vec<StoredUser> = staged.iter().filter_map(|raw| serde_json::from_str(raw).ok()).collect();
        users.sort_by(|left, right| left.created_at.cmp(&right.created_at));
        self.commit("the imported accounts", |tx| {
            for user in &users {
                tx.execute(
                    "INSERT OR IGNORE INTO users (name, hash, created_at) VALUES (?1, ?2, ?3)",
                    (&user.name, &user.password_phc, epoch_seconds(&user.created_at)),
                )?;
                tx.execute(
                    "INSERT OR IGNORE INTO kv (scope, key, value) VALUES (?1, ?2, ?3)",
                    (
                        STAMPS_SCOPE,
                        &user.name,
                        serde_json::to_string(&Stamps {
                            created_at: user.created_at.clone(),
                            updated_at: user.updated_at.clone(),
                            app: user.app,
                        })
                        .unwrap_or_else(|_| "{}".to_string()),
                    ),
                )?;
            }
            tx.execute("DELETE FROM kv WHERE scope = ?1", (scope,))?;
            Ok(())
        });
        users.len()
    }
}

/// This build's argon2id, at the parameters named at the top of the module.
fn argon2() -> Result<Argon2<'static>, UserError> {
    let params = Params::new(MEMORY_KIB, TIME_COST, PARALLELISM, None).map_err(|error| UserError::Io(error.to_string()))?;
    Ok(Argon2::new(Algorithm::Argon2id, Version::V0x13, params))
}

/// Hash a password into a PHC string, salt and all.
pub fn hash_password(password: &str) -> Result<String, UserError> {
    let salt = SaltString::generate(&mut OsRng);
    let hash = argon2()?
        .hash_password(password.as_bytes(), &salt)
        .map_err(|error| UserError::Io(error.to_string()))?;
    Ok(hash.to_string())
}

/// Verify against a PHC string. The cost parameters come from the *hash*, which
/// is what lets an older, cheaper hash still be checked before it is replaced.
fn verify_sync(phc: &str, password: &str) -> bool {
    let Ok(parsed) = PasswordHash::new(phc) else {
        return false;
    };
    Argon2::default().verify_password(password.as_bytes(), &parsed).is_ok()
}

/// Whether a stored hash is cheaper than what this build would produce.
///
/// Only ever upgrades. A hash made by a *newer*, more expensive build is left
/// alone: rolling a deployment back should not quietly weaken the file it shares
/// with the build it was rolled back from.
fn needs_rehash(phc: &str) -> bool {
    let Ok(parsed) = PasswordHash::new(phc) else {
        return true;
    };
    if parsed.algorithm.as_str() != Algorithm::Argon2id.ident().as_str() {
        return true;
    }
    let Ok(params) = Params::try_from(&parsed) else {
        return true;
    };
    params.m_cost() < MEMORY_KIB || params.t_cost() < TIME_COST || params.p_cost() < PARALLELISM
}

/// Whether `name` is a legal user name: `[a-z0-9._-]{1,32}`.
///
/// Refused rather than sanitised, in the spirit of
/// [`droppen_instance::instance::valid_name`]: a name that is silently lower-cased is a name
/// the person who typed it cannot find again, and one that is silently stripped
/// is two accounts that collapse into one.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_USERNAME
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'_' || b == b'-')
}

fn check_name(name: &str) -> Result<String, UserError> {
    if valid_name(name) {
        Ok(name.to_string())
    } else {
        Err(UserError::Invalid(format!(
            "a user name is 1-{MAX_USERNAME} characters of a-z, 0-9, '.', '_' or '-': {name:?}"
        )))
    }
}

/// The password rules, all of them.
///
/// No character-class rule on purpose: "one upper, one digit, one symbol" pushes
/// people towards `Password1!`, which is shorter *and* more guessable than the
/// twelve characters this asks for instead. Length plus a list of the answers
/// everyone gives is the whole policy.
pub fn check_password(name: &str, password: &str) -> Result<(), UserError> {
    if password.chars().count() < MIN_PASSWORD_CHARS {
        return Err(UserError::Invalid(format!("a password is at least {MIN_PASSWORD_CHARS} characters long")));
    }
    if password.len() > MAX_PASSWORD_BYTES {
        return Err(UserError::Invalid(format!("a password is at most {MAX_PASSWORD_BYTES} bytes long")));
    }
    // Trimmed rather than rejected is how a password becomes un-typeable
    // somewhere else: the terminal that ate the space and the browser that kept
    // it would then disagree about what the password is.
    if password.trim() != password {
        return Err(UserError::Invalid("a password may not start or end with whitespace".into()));
    }
    if password.eq_ignore_ascii_case(name) {
        return Err(UserError::Invalid("a password may not be the user name".into()));
    }
    let lowered = password.to_lowercase();
    if WORST_PASSWORDS.contains(&lowered.as_str()) {
        return Err(UserError::Invalid("that password is one of the most common ones; pick another".into()));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
