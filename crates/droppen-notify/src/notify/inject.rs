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
mod tests;
