//! The two Claude config roots remote-hand knows about.
//!
//! Claude Code keeps everything (projects, live-session registrations,
//! credentials) under one config root, chosen by `CLAUDE_CONFIG_DIR`.
//! remote-hand knows two of them:
//!
//! * **local** — `~/.claude`, the user's own login. Never touched by the account
//!   machinery: sessions there spawn with the user's own login. Everything in
//!   it is **external** to this server — browsable, but not its own.
//! * **managed** — the root *this instance* owns, at
//!   `<data>/instances/<name>/claude`, used for every session that runs under one
//!   of the stored accounts. The token is injected per spawn, so a single managed
//!   root serves all accounts.
//!
//! The managed root is per-instance, and that is what makes the session list mean
//! something: a server's own sessions are the ones in its own root, so two
//! remote-hands on one machine cannot list — let alone resume — each other's.
//! Only these two roots are ever read. A sibling instance's directory is not
//! scanned, not watched and not searched by id: [`ClaudeRoot::ALL`] is exactly
//! "self and local", and nothing else enumerates roots.
//!
//! The roots hang off a [`Paths`], which resolves both of them once at
//! construction, so a test can point a whole server at a synthetic tree without
//! touching process-global state. [`droppen_instance::paths::env_dir`] is the
//! only place the `DROPPEN_CLAUDE_*_ROOT` environment seams — or any other
//! directory override — are read.

use std::path::PathBuf;

use droppen_instance::paths::{ClaudeRoot, Paths};

/// The two roots of one instance, as its [`Paths`] resolved them when it was
/// built, and where Claude Code keeps things under them.
///
/// Its own type rather than functions of [`Paths`], so that the layout under a
/// root is this module's to say; [`Paths::claude_root`] stays where a root
/// itself is resolved.
#[derive(Debug, Clone)]
pub struct ClaudeRoots {
    local: PathBuf,
    managed: PathBuf,
}

impl ClaudeRoots {
    /// The roots of the instance `paths` names.
    pub fn of(paths: &Paths) -> Self {
        Self {
            local: paths.claude_root(ClaudeRoot::Local),
            managed: paths.claude_root(ClaudeRoot::Managed),
        }
    }

    /// The directory a root lives in.
    pub fn dir(&self, root: ClaudeRoot) -> PathBuf {
        match root {
            ClaudeRoot::Local => self.local.clone(),
            ClaudeRoot::Managed => self.managed.clone(),
        }
    }

    /// `<root>/projects` — one directory per project, each holding `<uuid>.jsonl`.
    pub fn projects_dir(&self, root: ClaudeRoot) -> PathBuf {
        self.dir(root).join("projects")
    }

    /// `~/.claude/projects` — one directory per project, each holding `<uuid>.jsonl`.
    ///
    /// The *local* root only; [`ClaudeRoots::managed_projects`] is the managed one and
    /// [`ClaudeRoots::projects_dirs`] the fan-out over both.
    pub fn local_projects(&self) -> PathBuf {
        self.projects_dir(ClaudeRoot::Local)
    }

    /// The projects directory of the root remote-hand owns for account sessions.
    pub fn managed_projects(&self) -> PathBuf {
        self.projects_dir(ClaudeRoot::Managed)
    }

    /// Every projects directory a Claude session can live in, local first.
    pub fn projects_dirs(&self) -> [(ClaudeRoot, PathBuf); 2] {
        ClaudeRoot::ALL.map(|root| (root, self.projects_dir(root)))
    }

    /// `<root>/sessions` — where a running CLI registers its pid.
    pub fn live_dir(&self, root: ClaudeRoot) -> PathBuf {
        self.dir(root).join("sessions")
    }

    /// Create the managed root if it is missing, and return it.
    pub async fn ensure_managed(&self) -> std::io::Result<PathBuf> {
        let dir = self.dir(ClaudeRoot::Managed);
        tokio::fs::create_dir_all(&dir).await?;
        Ok(dir)
    }
}

impl ClaudeRoots {
    /// The managed root's `.credentials.json`, when there is one.
    ///
    /// Not a refusal: claude 2.1.266 reads the environment rather than the file
    /// (verified with a bogus file next to a valid `CLAUDE_CODE_OAUTH_TOKEN`), so
    /// the file is worth a log line and nothing more. An older claude lets the file
    /// outrank the injected token, so the log line names it. Refusing would only
    /// make the root's own login and account sessions mutually exclusive.
    pub async fn managed_file_credentials(&self) -> Option<PathBuf> {
        let path = self.dir(ClaudeRoot::Managed).join(".credentials.json");
        tokio::fs::metadata(&path).await.ok().map(|_| path)
    }

    /// The local root's `.credentials.json`, read only for the plan label.
    pub fn local_credentials(&self) -> PathBuf {
        self.dir(ClaudeRoot::Local).join(".credentials.json")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths() -> Paths {
        Paths::new(PathBuf::from("/home/me"))
    }

    #[test]
    fn the_roots_default_under_the_home_directory() {
        let paths = paths();
        assert_eq!(ClaudeRoots::of(&paths).dir(ClaudeRoot::Local), PathBuf::from("/home/me/.claude"));
        assert_eq!(
            ClaudeRoots::of(&paths).dir(ClaudeRoot::Managed),
            PathBuf::from("/home/me/.local/share/remote-hand/instances/default/claude"),
            "the managed root lives inside the directory this instance owns"
        );
        assert_eq!(ClaudeRoots::of(&paths).projects_dir(ClaudeRoot::Local), PathBuf::from("/home/me/.claude/projects"));
        assert_eq!(ClaudeRoots::of(&paths).live_dir(ClaudeRoot::Local), PathBuf::from("/home/me/.claude/sessions"));
    }

    /// The point of the whole change: two servers on one machine have disjoint
    /// managed roots, so neither can list, resume or watch the other's sessions.
    #[test]
    fn two_instances_have_disjoint_managed_roots() {
        let a = Paths::for_instance(PathBuf::from("/home/me"), "a");
        let b = Paths::for_instance(PathBuf::from("/home/me"), "b");
        assert_ne!(ClaudeRoots::of(&a).dir(ClaudeRoot::Managed), ClaudeRoots::of(&b).dir(ClaudeRoot::Managed));
        assert_eq!(
            ClaudeRoots::of(&a).dir(ClaudeRoot::Local),
            ClaudeRoots::of(&b).dir(ClaudeRoot::Local),
            "the user's own root is shared: it is external to both"
        );
    }

    /// The layout is spelled once, in `droppen_instance::instance`; `Paths` must agree with
    /// the directory the lock and the shims actually live in.
    #[test]
    fn the_paths_and_the_instance_dirs_agree_on_the_root() {
        let paths = Paths::for_instance(PathBuf::from("/home/me"), "ci-1");
        let dirs = droppen_instance::instance::InstanceDirs::new(&paths.data_dir(), "ci-1").expect("valid name");
        assert_eq!(paths.instance_dir(), dirs.root());
    }
}
