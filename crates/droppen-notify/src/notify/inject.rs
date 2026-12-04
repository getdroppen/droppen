//! Putting `droppen-notify` and its skill inside a session.
//!
//! Two things have to be true before an agent can nudge, and they are separate
//! on purpose.
//!
//! * **The program has to exist and be reachable.** A directory of one file,
//!   prepended to the spawn's `PATH`. That part is unconditional in the sense
//!   that matters: whenever a channel is configured, every CLI this server
//!   starts can run `droppen-notify`, whichever CLI it is and whichever Claude root
//!   it uses.
//! * **The agent has to know it is there, and when to reach for it.** That is
//!   the skill, and it is written into the Claude root this server *owns*. It is
//!   never written into the user's own `~/.claude`: that directory is theirs, it
//!   is shared with every other thing they run `claude` for, and a server that
//!   scattered files through it would be a server you could not uninstall. A
//!   session on the local login therefore gets the command and not the skill —
//!   which is the honest trade, and is what [`skill_root`] exists to make
//!   explicit rather than accidental.
//!
//! Both are refreshed on every spawn rather than installed once. The program
//! names the server binary by absolute path, and a self-upgrade moves that
//! binary; the skill's text changes when this file does. Checking two small
//! files immediately before starting a process that is about to cost seconds is
//! not a cost worth optimising, and "the file on disk is what this build meant"
//! is worth a great deal when the alternative is an install that is one upgrade
//! stale for the rest of its life. A file that differs is replaced, never
//! rewritten in place, because other sessions are using it: see
//! [`replace_file`].
//!
//! Nothing in here can fail a spawn. A session that cannot notify is a session;
//! a session that would not start because a notification could not be set up is
//! a bug with a very unhappy user attached.

use std::path::{Path, PathBuf};

use droppen_instance::instance::InstanceDirs;
use droppen_instance::paths::Paths;
use droppen_base::process_env::Env;
use droppen_sessions::Source;

use super::{cli, store, token};

/// The skill's name, which is also its directory and how the CLI lists it.
const SKILL_NAME: &str = cli::NAME;

/// `<instance>/session-bin` — the one directory this server adds to a spawn's
/// `PATH`.
///
/// Instance-scoped, like every other directory a spawned process is pointed at:
/// the script inside it names *this* server's binary and carries *this*
/// instance's tokens, so a sibling instance finding it on a shared path would
/// be a session notifying through a server that does not own it.
pub fn bin_dir(instance: &InstanceDirs) -> PathBuf {
    instance.root().join("session-bin")
}

/// Where a Claude spawn's skills are discovered, given the environment it will
/// run with — or `None` when that is somewhere this server will not write.
///
/// Claude Code reads personal skills out of `$CLAUDE_CONFIG_DIR/skills`, and
/// the server's `provider::owned_claude_env` sets that variable to the root this
/// instance owns. So the presence of the variable in the spawn environment is
/// exactly the question "is this a root remote-hand owns" — which is the
/// question that decides whether writing a file into it is housekeeping or
/// trespass. A spawn with no `CLAUDE_CONFIG_DIR` is running against the user's
/// own `~/.claude` and gets `None`.
pub fn skill_root(env: &Env) -> Option<PathBuf> {
    let dir = env.get("CLAUDE_CONFIG_DIR").filter(|value| !value.is_empty())?;
    Some(PathBuf::from(dir).join("skills").join(SKILL_NAME))
}

/// The one line of shell between an agent and [`NotifyArgs::run`](super::cli::NotifyArgs::run).
///
/// `"$@"` is the whole trick: it is the only construct in POSIX shell that
/// passes arguments through without re-splitting or re-expanding them, so a
/// title full of quotes, backticks and `$` reaches `serde_json` as the string
/// the model wrote. See [`cli`] for why that matters enough to spend a process
/// on.
///
/// Pure, so the quoting can be asserted against a path with a quote in it —
/// which is not hypothetical: `$HOME` is whatever the account is called.
pub fn program_text(binary: &Path) -> String {
    // POSIX single quotes take everything literally except a single quote,
    // which is escaped by ending the string, adding an escaped quote, and
    // starting a new one.
    let quote = |path: &Path| path.to_string_lossy().replace('\'', r"'\''");
    // The binary this session started with, then the two sidecar names beside
    // it: an app update replaces `remote-hand-server` with `droppen-server`
    // (or changes the other way), and a run that outlives it must still find
    // the one now installed without waiting for the next spawn to rewrite this.
    let mut candidates = vec![binary.to_path_buf()];
    if let Some(parent) = binary.parent() {
        for name in [droppen_base::program::DROPPEN_SERVER, droppen_base::program::LEGACY_COMMAND] {
            let candidate = parent.join(name);
            if candidate != binary && !candidates.contains(&candidate) {
                candidates.push(candidate);
            }
        }
    }
    let candidates = candidates.iter().map(|path| format!("'{}'", quote(path))).collect::<Vec<_>>().join(" ");
    let name = cli::NAME;
    format!(
        "#!/bin/sh\n\
         # {name} — tell the person running Droppen something worth being\n\
         # interrupted for. Written by Droppen when this session started;\n\
         # edits are overwritten on the next spawn.\n\
         #\n\
         # usage: {name} <title> [body] [--level passive|active|time-sensitive]\n\
         for p in {candidates}; do [ -x \"$p\" ] && exec \"$p\" notify \"$@\"; done\n\
         exit 127\n"
    )
}

/// Write the program, and hand back the directory it is in.
async fn ensure_program(instance: &InstanceDirs) -> std::io::Result<PathBuf> {
    let dir = bin_dir(instance);
    tokio::fs::create_dir_all(&dir).await?;
    let binary = droppen_pty::shim_program();
    write_executable(&dir.join(cli::NAME), program_text(&binary).as_bytes()).await?;
    Ok(dir)
}

/// [`replace_file`] at `0755`.
///
/// Nothing secret is in it — the token is in the environment, not the file — so
/// this is the ordinary mode an executable has.
async fn write_executable(path: &Path, body: &[u8]) -> std::io::Result<()> {
    replace_file(path, body, Some(0o755)).await
}

/// Put `body` at `path`, with `mode` when one is given, by replacing the file
/// rather than rewriting it.
///
/// Every session of this instance shares these files, and a spawn writes them
/// while other sessions' agents may be running the program or their CLI reading
/// the skill. Truncating the file in place opens a window in which it is empty
/// or half written, and whoever opens it then runs nothing (`sh` takes an empty
/// script as success, so a notification is lost without a word) or half a
/// script. So the bytes go into a temp file beside it, which gets its mode and
/// is then renamed over it: a process that has the old file open keeps the old
/// inode, the next one opens the whole new file, and there is no moment the
/// file is there but cannot run. The temp name is unique, so two spawns writing
/// at once never share one. A write that fails, or whose spawn is dropped at an
/// await, takes its temp away with it; one left by a process that died, or by
/// a spawn dropped while the temp was still being created, is swept by a later
/// call (see [`sweep_temps`]).
///
/// A file that already holds `body` at `mode` is left alone. The mode is set
/// rather than left to the umask, and checked, because a file left behind by an
/// earlier build keeps whatever it had.
///
/// One window is left, on Linux, and it is far narrower than the one this
/// closes. A process this server forks while a temp is open holds that temp
/// open for writing until it execs, and running the program by name after the
/// rename and before that exec fails with ETXTBSY. That gap is the
/// microseconds from a fork to its exec, where writing in place exposed the
/// whole write; closing it too would mean holding every spawn off while a file
/// is written.
///
/// Off Unix the mode is ignored, and `rename` replaces the file unless something
/// has it open without delete sharing; then the write fails and the old file
/// stays whole.
async fn replace_file(path: &Path, body: &[u8], mode: Option<u32>) -> std::io::Result<()> {
    sweep_temps(path).await;
    if holds(path, body, mode).await {
        return Ok(());
    }
    let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = path.with_file_name(format!(".{name}.{}.tmp", uuid::Uuid::new_v4()));
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    if let Some(mode) = mode {
        options.mode(mode);
    }
    let handle = options.open(&tmp).await?;
    let mut temp = Temp { path: tmp, renamed: false };
    #[cfg(test)]
    tests::stall(&temp.path).await;
    fill(handle, body, mode).await?;
    tokio::fs::rename(&temp.path, path).await?;
    temp.renamed = true;
    Ok(())
}

/// A temp file [`replace_file`] created, removed when this is dropped unless it
/// was renamed into place: on an error, and when the spawn is dropped at an
/// await, which no code after that await would see.
struct Temp {
    path: PathBuf,
    renamed: bool,
}

impl Drop for Temp {
    fn drop(&mut self) {
        if !self.renamed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// How old one of [`replace_file`]'s temps has to be before a later call takes
/// it as left behind: far longer than any write still in progress takes.
const STALE_TEMP: std::time::Duration = std::time::Duration::from_secs(10 * 60);

/// Remove the temps [`replace_file`] left beside `path` and never renamed.
///
/// Only names it makes for this very file (`.<name>.<uuid>.tmp`), only regular
/// files, and only once they are [`STALE_TEMP`] old, so a write in progress
/// keeps its own and nothing else in the directory is touched. Best effort:
/// what cannot be read or removed is left for the next call.
async fn sweep_temps(path: &Path) {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        return;
    };
    let prefix = format!(".{}.", name.to_string_lossy());
    let Ok(mut entries) = tokio::fs::read_dir(dir).await else {
        return;
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let file_name = entry.file_name();
        let ours = file_name
            .to_str()
            .and_then(|file_name| file_name.strip_prefix(&prefix))
            .and_then(|rest| rest.strip_suffix(".tmp"))
            .is_some_and(|id| uuid::Uuid::try_parse(id).is_ok());
        if !ours {
            continue;
        }
        // Not followed through a link: a file of that name that is not a
        // regular file is not one this wrote.
        let stale = entry
            .metadata()
            .await
            .is_ok_and(|meta| meta.is_file() && meta.modified().ok().and_then(|at| at.elapsed().ok()).is_some_and(|age| age > STALE_TEMP));
        if stale {
            let _ = tokio::fs::remove_file(entry.path()).await;
        }
    }
}

/// Write `body` into a temp just created, wait for it to land, and give it its
/// mode.
///
/// Takes the handle by value so its descriptor is closed when this returns,
/// before the rename: a file renamed into place while this process still had
/// it open for writing could not be run (ETXTBSY).
async fn fill(mut handle: tokio::fs::File, body: &[u8], mode: Option<u32>) -> std::io::Result<()> {
    use tokio::io::AsyncWriteExt;

    handle.write_all(body).await?;
    // Waits for the write to land: a file renamed into place with it still in
    // flight would be the half-written file this exists to avoid.
    handle.flush().await?;
    #[cfg(unix)]
    if let Some(mode) = mode {
        use std::os::unix::fs::PermissionsExt;
        handle.set_permissions(std::fs::Permissions::from_mode(mode)).await?;
    }
    #[cfg(not(unix))]
    let _ = mode;
    Ok(())
}

/// Whether `path` already holds `body`, at `mode` when one is given.
async fn holds(path: &Path, body: &[u8], mode: Option<u32>) -> bool {
    if !tokio::fs::read(path).await.is_ok_and(|current| current == body) {
        return false;
    }
    #[cfg(unix)]
    if let Some(mode) = mode {
        use std::os::unix::fs::PermissionsExt;
        return tokio::fs::metadata(path)
            .await
            .is_ok_and(|meta| meta.permissions().mode() & 0o7777 == mode);
    }
    #[cfg(not(unix))]
    let _ = mode;
    true
}

/// The skill, verbatim.
///
/// Kept in the binary rather than on disk so an installed server and the build
/// that made it can never disagree about what the agent was told, and so a
/// half-written file cannot survive a crash as a skill that says something else.
pub const SKILL: &str = include_str!("SKILL.md");

/// Put the skill in a root, or take it out again.
///
/// Removal matters as much as installation and is the reason this is one
/// function: a user who turns notifications off has to stop being offered a
/// tool that can only refuse, and the next spawn is the first moment anything
/// runs that could tidy up after them.
async fn set_skill(root: &Path, wanted: bool) -> std::io::Result<()> {
    if !wanted {
        return remove_dir(root).await;
    }
    tokio::fs::create_dir_all(root).await?;
    replace_file(&root.join("SKILL.md"), SKILL.as_bytes(), None).await
}

/// Remove a directory and what is in it; one that is not there is fine.
async fn remove_dir(dir: &Path) -> std::io::Result<()> {
    match tokio::fs::remove_dir_all(dir).await {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// `PATH` with `dir` in front of it.
///
/// In front rather than behind, so a `droppen-notify` earlier on the path — there is
/// no reason for one to exist, but "no reason" is not "cannot" — does not
/// silently become the one an agent reaches. Split out so the join is asserted
/// on the case that actually bites: an environment with no `PATH` at all, where
/// a naive `format!` leaves a trailing colon, and a trailing colon on `PATH`
/// means the current directory.
pub fn path_with(dir: &Path, existing: Option<&str>) -> String {
    let dir = dir.to_string_lossy().into_owned();
    match existing.filter(|value| !value.is_empty()) {
        Some(existing) => format!("{dir}:{existing}"),
        None => dir,
    }
}

/// Give a spawn everything it needs to nudge, or leave it exactly as it was.
///
/// Called immediately before a CLI is started, with the environment that CLI
/// will run with. Every failure inside is logged and dropped: see the module
/// note on why none of them may reach the caller.
pub async fn decorate(paths: &Paths, instance: &InstanceDirs, source: Source, id: &str, env: &mut Env) {
    let live = store::read(paths).await.is_live();

    // The skill is settled either way, because "either way" is the point: a
    // channel that has been turned off leaves a directory behind that would go
    // on advertising a tool to every future session.
    if let Some(root) = skill_root(env) {
        if let Err(error) = set_skill(&root, live).await {
            tracing::warn!(%error, root = %root.display(), "notify: cannot settle the droppen-notify skill");
        }
    }
    if !live {
        return;
    }

    let secret = match store::secret(paths).await {
        Ok(secret) => secret,
        Err(error) => {
            tracing::warn!(%error, "notify: no usable token secret; this session cannot notify");
            return;
        }
    };
    let dir = match ensure_program(instance).await {
        Ok(dir) => dir,
        Err(error) => {
            tracing::warn!(%error, "notify: cannot install droppen-notify; this session cannot notify");
            return;
        }
    };
    let Some(url) = notify_url(instance) else {
        tracing::warn!("notify: this server has not written its port; this session cannot notify");
        return;
    };

    let key = droppen_sessions::attention::seen::key_of(source, id);
    env.insert("PATH".to_string(), path_with(&dir, env.get("PATH").map(String::as_str)));
    let token = token::mint(&secret, instance.name(), &key);
    env.insert(cli::URL_ENV.to_string(), url);
    env.insert(cli::TOKEN_ENV.to_string(), token);
}

/// Where this server is listening, as an address a child on this host can reach.
///
/// Read from the port file rather than remembered, because the port file is
/// written by the owner after the bind and is therefore the only account that is
/// true for a server started on port 0. Loopback rather than the configured
/// host: a server binds `127.0.0.1` or `0.0.0.0`, and a child on the same
/// machine reaches both there — while `0.0.0.0` is not an address anything can
/// connect *to*.
fn notify_url(instance: &InstanceDirs) -> Option<String> {
    let raw = std::fs::read_to_string(instance.port_file()).ok()?;
    let port: u16 = raw.trim().parse().ok()?;
    Some(format!("http://127.0.0.1:{port}{}", super::NOTIFY_PATH))
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::Arc;
    use std::time::Duration;

    use tokio::sync::Notify;

    /// Directories whose writes stall between creating the file they write and
    /// putting its bytes in, for how long, and what is told when one does: the
    /// window a busy disk opens, held open long enough for a test to stand in it.
    /// Keyed by directory so tests running side by side stall only their own.
    static STALLED: std::sync::Mutex<Vec<(PathBuf, Duration, Arc<Notify>)>> = std::sync::Mutex::new(Vec::new());

    /// Stall every write into `dir` for `how_long`; the returned [`Notify`] is
    /// told each time one starts to.
    fn stall_writes_in(dir: &Path, how_long: Duration) -> Arc<Notify> {
        let stalling = Arc::new(Notify::new());
        STALLED.lock().expect("stalled").push((dir.to_path_buf(), how_long, stalling.clone()));
        stalling
    }

    pub(super) async fn stall(path: &Path) {
        let stalled = STALLED
            .lock()
            .expect("stalled")
            .iter()
            .find(|(dir, ..)| Some(dir.as_path()) == path.parent())
            .map(|(_, how_long, stalling)| (*how_long, stalling.clone()));
        if let Some((how_long, stalling)) = stalled {
            stalling.notify_one();
            tokio::time::sleep(how_long).await;
        }
    }

    /// The names in `dir` that end in `.tmp`.
    fn temps(dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .expect("read_dir")
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".tmp"))
            .collect()
    }

    /// Every session of an instance runs the one script, and every spawn writes
    /// it again: an agent that runs it while another session is being started
    /// must get a whole script, the old one or the new one, never an empty file
    /// (which `sh` runs as nothing, and the notification is lost) or half of one.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_script_rewritten_while_it_runs_is_always_whole() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        let dir = tempfile::tempdir().expect("tempdir");
        let mut versions = Vec::new();
        for name in ["one", "two"] {
            let binary = dir.path().join(format!("fake-{name}"));
            std::fs::write(&binary, format!("#!/bin/sh\nprintf '{name} %s\\n' \"$1\"\n")).expect("fake");
            std::fs::set_permissions(&binary, std::os::unix::fs::PermissionsExt::from_mode(0o755)).expect("chmod");
            versions.push(program_text(&binary));
        }
        let script = dir.path().join(cli::NAME);
        write_executable(&script, versions[0].as_bytes()).await.expect("first write");
        stall_writes_in(dir.path(), Duration::from_millis(5));

        let stop = Arc::new(AtomicBool::new(false));
        let runs = Arc::new(AtomicUsize::new(0));
        let agents: Vec<_> = (0..2)
            .map(|_| {
                let (script, stop, runs) = (script.clone(), stop.clone(), runs.clone());
                // `sh <script>` is what the kernel runs for a `#!/bin/sh`
                // file, and what is read is what this asserts on. Run by name,
                // it would also meet the window `replace_file` leaves: a child
                // forked while a temp was open still holds it for writing,
                // after the rename, until the child execs (ETXTBSY). The
                // server forks its spawns the same way, so the window is there
                // too, only far narrower than the in-place write was; here two
                // threads fork without pause, which would hit it on purpose.
                std::thread::spawn(move || {
                    let mut wrong = Vec::new();
                    while !stop.load(Ordering::Relaxed) {
                        let out = std::process::Command::new("/bin/sh").arg(&script).arg("x").output().expect("run");
                        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
                        if !out.status.success() || !(stdout == "one notify\n" || stdout == "two notify\n") {
                            wrong.push(format!("{:?} {stdout:?} {:?}", out.status, String::from_utf8_lossy(&out.stderr)));
                        }
                        runs.fetch_add(1, Ordering::Relaxed);
                    }
                    wrong
                })
            })
            .collect();

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let mut writes = 0;
        while (writes < 50 || runs.load(Ordering::Relaxed) < 200) && std::time::Instant::now() < deadline {
            writes += 1;
            write_executable(&script, versions[writes % 2].as_bytes()).await.expect("rewrite");
        }
        stop.store(true, Ordering::Relaxed);
        let wrong: Vec<String> = agents.into_iter().flat_map(|agent| agent.join().expect("agent")).collect();
        let runs = runs.load(Ordering::Relaxed);
        assert!(writes >= 50 && runs >= 200, "only {runs} runs in {writes} writes");
        assert!(
            wrong.is_empty(),
            "{} of {runs} runs during {writes} writes saw a broken script: {:?}",
            wrong.len(),
            &wrong[..wrong.len().min(5)]
        );
        assert_eq!(temps(dir.path()), Vec::<String>::new(), "every temp was renamed");
    }

    /// A spawn dropped in the middle of writing the program (its request gone,
    /// say) takes its temp with it and leaves the program as it was.
    #[tokio::test]
    async fn a_write_dropped_halfway_leaves_no_temp_behind() {
        let dir = tempfile::tempdir().expect("tempdir");
        let script = dir.path().join(cli::NAME);
        write_executable(&script, b"#!/bin/sh\nexit 1\n").await.expect("first");
        let stalling = stall_writes_in(dir.path(), Duration::from_secs(60));

        let mut write = Box::pin(write_executable(&script, b"#!/bin/sh\nexit 2\n"));
        tokio::select! {
            _ = &mut write => panic!("the write was meant to stall"),
            () = stalling.notified() => {}
        }
        assert_eq!(temps(dir.path()).len(), 1, "the temp is there while the write is in progress");
        drop(write);
        assert_eq!(temps(dir.path()), Vec::<String>::new(), "and gone with the write");
        assert_eq!(std::fs::read(&script).expect("read"), b"#!/bin/sh\nexit 1\n");
    }

    /// A temp no guard could take away (a spawn dropped while the temp was
    /// still being created, a server killed) is swept by a later call, even one
    /// with nothing to write, once it is old enough that no write in progress
    /// can own it. A young one, and anything not named as this file's temp, is
    /// left alone.
    #[tokio::test]
    async fn stale_temps_of_the_file_are_swept_and_nothing_else_is() {
        let dir = tempfile::tempdir().expect("tempdir");
        let script = dir.path().join(cli::NAME);
        write_executable(&script, b"#!/bin/sh\n").await.expect("first");

        let old = STALE_TEMP + Duration::from_secs(60);
        let made = |name: String, age: Duration| {
            let file = std::fs::File::create(dir.path().join(&name)).expect("create");
            file.set_modified(std::time::SystemTime::now() - age).expect("age");
            name
        };
        let stale = made(format!(".{}.{}.tmp", cli::NAME, uuid::Uuid::new_v4()), old);
        let young = made(format!(".{}.{}.tmp", cli::NAME, uuid::Uuid::new_v4()), Duration::ZERO);
        let not_ours = [
            made(format!(".SKILL.md.{}.tmp", uuid::Uuid::new_v4()), old),
            made(format!(".{}.not-a-uuid.tmp", cli::NAME), old),
            made(format!("{}.{}.tmp", cli::NAME, uuid::Uuid::new_v4()), old),
        ];

        write_executable(&script, b"#!/bin/sh\n").await.expect("unchanged");
        let left = temps(dir.path());
        assert!(!left.contains(&stale), "{left:?}");
        assert!(left.contains(&young), "a write in progress keeps its temp: {left:?}");
        for name in not_ours {
            assert!(left.contains(&name), "{name} is not this file's temp: {left:?}");
        }
    }

    /// A spawn that finds the program already as this build means it leaves it
    /// alone; one that finds other bytes, or the right bytes at the wrong mode,
    /// replaces it.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_program_is_replaced_only_when_it_differs() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        let dir = tempfile::tempdir().expect("tempdir");
        let script = dir.path().join(cli::NAME);
        let inode = || std::fs::metadata(&script).expect("stat").ino();
        let mode = || std::fs::metadata(&script).expect("stat").permissions().mode() & 0o7777;

        write_executable(&script, b"#!/bin/sh\nexit 1\n").await.expect("first");
        let first = inode();
        write_executable(&script, b"#!/bin/sh\nexit 1\n").await.expect("same");
        assert_eq!(inode(), first, "the same bytes are not written again");

        write_executable(&script, b"#!/bin/sh\nexit 2\n").await.expect("other");
        assert_ne!(inode(), first, "other bytes are a new file, renamed over the old one");
        assert_eq!(std::fs::read(&script).expect("read"), b"#!/bin/sh\nexit 2\n");
        assert_eq!(mode(), 0o755);

        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o644)).expect("chmod");
        let unrunnable = inode();
        write_executable(&script, b"#!/bin/sh\nexit 2\n").await.expect("mode");
        assert_ne!(inode(), unrunnable, "a file an agent cannot run is not left as it is");
        assert_eq!(mode(), 0o755);
    }

    /// A write that cannot land takes its temp file with it.
    #[tokio::test]
    async fn a_failed_replace_leaves_no_temp_behind() {
        let dir = tempfile::tempdir().expect("tempdir");
        // A directory with something in it cannot be renamed over.
        let blocked = dir.path().join(cli::NAME);
        std::fs::create_dir_all(blocked.join("inside")).expect("mkdir");

        write_executable(&blocked, b"#!/bin/sh\n")
            .await
            .expect_err("nothing replaces a directory");
        assert_eq!(temps(dir.path()), Vec::<String>::new(), "the temp was removed");
    }

    #[test]
    fn the_program_quotes_its_binary_and_passes_the_arguments_through() {
        let text = program_text(Path::new("/usr/local/bin/remote-hand-server"));
        assert!(text.starts_with("#!/bin/sh\n"));
        assert!(text.contains("# usage: droppen-notify <title>"), "{text}");
        assert!(text.contains("for p in '/usr/local/bin/remote-hand-server'"), "{text}");
        assert!(text.contains("exec \"$p\" notify \"$@\""), "{text}");

        // A home directory with a quote in it is a home directory.
        let text = program_text(Path::new("/Users/o'brien/bin/remote-hand-server"));
        assert!(text.contains(r"'/Users/o'\''brien/bin/remote-hand-server'"), "{text}");
        // Whatever the path, the arguments are passed through untouched.
        assert!(text.contains("\"$@\""), "re-splitting the arguments is the bug this exists to avoid");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_script_falls_back_to_the_sidecar_name_beside_a_replaced_binary() {
        let dir = tempfile::tempdir().expect("tempdir");
        let old = dir.path().join("remote-hand-server");
        let new = dir.path().join(droppen_base::program::DROPPEN_SERVER);
        std::fs::write(&new, "#!/bin/sh\nprintf '%s|%s\\n' \"$1\" \"$2\"\n").expect("fake");
        std::fs::set_permissions(&new, std::os::unix::fs::PermissionsExt::from_mode(0o755)).expect("chmod");
        let script = dir.path().join(cli::NAME);
        write_executable(&script, program_text(&old).as_bytes()).await.expect("write");
        let out = std::process::Command::new("/bin/sh")
            .arg(&script)
            .arg("after an update")
            .output()
            .expect("run");
        assert_eq!(String::from_utf8_lossy(&out.stdout), "notify|after an update\n");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_script_runs_and_passes_its_arguments_through() {
        let dir = tempfile::tempdir().expect("tempdir");
        // A stand-in for the server binary: prints the arguments it was given.
        let binary = dir.path().join("fake-server");
        std::fs::write(&binary, "#!/bin/sh\nprintf '%s|%s\\n' \"$1\" \"$2\"\n").expect("fake");
        std::fs::set_permissions(&binary, std::os::unix::fs::PermissionsExt::from_mode(0o755)).expect("chmod");
        let script = dir.path().join(cli::NAME);
        write_executable(&script, program_text(&binary).as_bytes()).await.expect("write");
        let out = std::process::Command::new("/bin/sh")
            .arg(&script)
            .arg("a title with $HOME and `ticks`")
            .output()
            .expect("run");
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "notify|a title with $HOME and `ticks`\n"
        );
    }

    #[test]
    fn the_skill_only_goes_into_a_root_this_server_owns() {
        let mut env = Env::new();
        assert_eq!(skill_root(&env), None, "a session on the user's own ~/.claude is left alone");

        env.insert("CLAUDE_CONFIG_DIR".into(), String::new());
        assert_eq!(skill_root(&env), None, "and so is an empty override");

        env.insert("CLAUDE_CONFIG_DIR".into(), "/data/instances/default/claude".into());
        assert_eq!(
            skill_root(&env),
            Some(PathBuf::from("/data/instances/default/claude/skills/droppen-notify"))
        );
    }

    #[test]
    fn the_bin_directory_goes_in_front_and_never_leaves_an_empty_entry() {
        let dir = Path::new("/data/instances/default/session-bin");
        assert_eq!(path_with(dir, Some("/usr/bin:/bin")), "/data/instances/default/session-bin:/usr/bin:/bin");
        assert_eq!(
            path_with(dir, None),
            "/data/instances/default/session-bin",
            "a trailing colon on PATH means the current directory"
        );
        assert_eq!(path_with(dir, Some("")), "/data/instances/default/session-bin");
    }

    #[tokio::test]
    async fn a_skill_is_installed_and_then_taken_away_again() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("claude/skills/droppen-notify");

        set_skill(&root, false).await.expect("removing what was never there is not a failure");
        set_skill(&root, true).await.expect("install");
        let body = std::fs::read_to_string(root.join("SKILL.md")).expect("skill");
        assert!(body.starts_with("---\nname: droppen-notify\n"), "the CLI reads the frontmatter first");

        set_skill(&root, false).await.expect("remove");
        assert!(!root.exists(), "a channel that is off must stop advertising a tool that can only refuse");
    }

    /// A Claude session gets its own channel under the `DROPPEN_*` names, and
    /// nothing of a channel this server inherited: started inside an older
    /// server's session, it holds that session's token under the old names too
    /// ([`droppen_base::env::OLDER_HANDOFFS`]), and its sessions must not.
    #[tokio::test]
    async fn a_decorated_env_carries_its_own_channel_and_no_inherited_one() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = Paths::for_instance(dir.path().to_path_buf(), "notifytest");
        let instance = InstanceDirs::new(&paths.data_dir(), "notifytest").expect("instance");
        instance.create().expect("create");
        let live = store::StoredNotify { enabled: true, endpoint: "https://bark.invalid/key".into(), ..Default::default() };
        store::write(&paths, &live).await.expect("store");
        std::fs::write(instance.port_file(), "4321").expect("port");

        let inherited = droppen_base::env::OLDER_HANDOFFS
            .iter()
            .chain(&[cli::URL_ENV, cli::TOKEN_ENV])
            .map(|name| (name.to_string(), "outer".to_string()));
        let mut env = droppen_base::process_env::clean_env_from(inherited, std::iter::empty::<(String, String)>());
        decorate(&paths, &instance, Source::Claude, "s1", &mut env).await;

        assert_eq!(env.get(cli::URL_ENV), Some(&format!("http://127.0.0.1:4321{}", super::super::NOTIFY_PATH)));
        assert!(env.get(cli::TOKEN_ENV).is_some_and(|token| token != "outer"), "its own token");
        for name in droppen_base::env::OLDER_HANDOFFS {
            assert!(!env.contains_key(name), "{name}: another session's");
        }
    }

    /// With notify off, a Claude session is not decorated, and the channel this
    /// server inherited does not stand in for one: the session has none.
    #[tokio::test]
    async fn with_notify_off_a_session_has_no_channel_at_all() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = Paths::for_instance(dir.path().to_path_buf(), "notifyoff");
        let instance = InstanceDirs::new(&paths.data_dir(), "notifyoff").expect("instance");
        instance.create().expect("create");
        std::fs::write(instance.port_file(), "4321").expect("port");

        let inherited = droppen_base::env::OLDER_HANDOFFS
            .iter()
            .chain(&[cli::URL_ENV, cli::TOKEN_ENV])
            .map(|name| (name.to_string(), "outer".to_string()));
        let mut env = droppen_base::process_env::clean_env_from(inherited, std::iter::empty::<(String, String)>());
        decorate(&paths, &instance, Source::Claude, "s1", &mut env).await;

        for name in droppen_base::env::OLDER_HANDOFFS.iter().chain(&[cli::URL_ENV, cli::TOKEN_ENV]) {
            assert!(!env.contains_key(*name), "{name}: another session's");
        }
    }

    /// The frontmatter is a contract with the CLI, not prose: a skill whose
    /// `name` does not match its directory, or whose `description` is missing,
    /// is a skill the model never hears about.
    #[test]
    fn the_skill_carries_the_frontmatter_the_cli_requires() {
        let mut lines = SKILL.lines();
        assert_eq!(lines.next(), Some("---"));
        let front: Vec<&str> = lines.by_ref().take_while(|line| *line != "---").collect();
        let front = front.join("\n");
        assert!(front.contains(&format!("name: {SKILL_NAME}")), "{front}");
        assert!(front.contains("description:"), "{front}");
        assert!(SKILL.contains("droppen-notify"), "the skill has to name the command it is about");
    }
}
