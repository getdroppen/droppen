//! An ACP agent's permission modes are its own: its `auto` may ask nobody. With
//! approvals off, a session starts such an agent only in the mode the agent
//! starts in by itself; with it on, in any. What counts is what the agent is
//! told (`session/set_config_option`, `session/set_mode`), so that is what
//! these read, from the agent's own log.

use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

const FAKE_AGENT: &str = include_str!("../../support/fake_acp_agent.py");

/// What became of a start.
#[derive(Debug, PartialEq)]
enum Start {
    /// Refused by the switch, and nothing ran.
    Refused,
    /// It ran, and the agent was told to switch to these modes, in order.
    Told(Vec<String>),
}

use Start::Refused;

fn told(modes: &[&str]) -> Start {
    Start::Told(modes.iter().map(|mode| mode.to_string()).collect())
}

/// A server with `boss` on it, and agents to start.
struct Agents {
    server: Server,
    home: tempfile::TempDir,
    program: PathBuf,
    starts: AtomicUsize,
    _cleanup: common::RunsCleanupGuard,
}

fn program(path: &Path, text: &str) {
    std::fs::write(path, text).expect("a program");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
}

impl Agents {
    async fn with_approvals(approvals: &str) -> Self {
        let home = tempfile::tempdir().expect("tempdir");
        let cleanup = common::RunsCleanupGuard::new(home.path());
        let (token, _) = home_of_boss(home.path()).await;
        let agent = home.path().join("fake-agent");
        program(&agent, FAKE_AGENT);
        Self {
            server: Server::start(
                home.path(),
                &token,
                &[
                    ("APP_AGENTS__APPROVALS", approvals),
                    // More starts than an hour, or one session, has.
                    ("APP_AGENTS__MAX_STARTS_PER_HOUR", "0"),
                    ("APP_AGENTS__MAX_ACTIVE_SPAWNED", "0"),
                ],
            )
            .await,
            home,
            program: agent,
            starts: AtomicUsize::new(0),
            _cleanup: cleanup,
        }
    }

    /// Configure `command` as the agent `id`, with the variables `env`.
    async fn add(&self, id: &str, command: &Path, env: &str) {
        let body = json!({"command": command.to_string_lossy(), "args": ["--acp", "--stdio"], "env": env});
        let path = format!("/api/acp/agents/{id}");
        let (status, body) = common::http_json(self.server.spawned.addr, "PUT", &path, None, Some(&body)).await;
        assert_eq!(status, 200, "{body}");
    }

    /// The agents every case below is about, by the modes they offer; each
    /// starts in the first.
    async fn add_all(&self) {
        for (id, env) in [
            ("asks", "FAKE_AGENT_MODES=ask,auto,yolo"),
            ("asks-legacy", "FAKE_AGENT_MODES=ask,auto,yolo\nFAKE_AGENT_LEGACY_MODES=1"),
            ("no-auto", "FAKE_AGENT_MODES=safe,yolo"),
            ("starts-in-auto", "FAKE_AGENT_MODES=auto,ask"),
            ("starts-in-yolo", "FAKE_AGENT_MODES=yolo,ask"),
            // It says it starts in a mode that is not on its list.
            ("elsewhere", "FAKE_AGENT_MODES=ask,auto\nFAKE_AGENT_STARTS_IN=other"),
            ("no-modes", "FAKE_AGENT_NO_MODES=1"),
        ] {
            self.add(id, &self.program, env).await;
        }
        self.add("not-there", Path::new("/not/there"), "").await;
    }

    fn directory(&self) -> PathBuf {
        let dir = self.home.path().join(format!("work-{}", self.starts.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir_all(&dir).expect("a directory");
        dir
    }

    /// `boss` starts `agent`, naming `permission`.
    async fn start(&self, agent: &str, permission: Option<&str>) -> Start {
        let dir = self.directory();
        let mut body = json!({"source": "acp", "acpAgent": agent, "cwd": dir.to_string_lossy(), "initialPrompt": "hello", "statusReceipts": false});
        if let Some(permission) = permission {
            body["permission"] = json!(permission);
        }
        let (status, answer) = self.server.as_boss("POST", "/api/agents/sessions", Some(&body)).await;
        if status == 403 {
            let said = answer["error"].as_str().unwrap_or_default();
            assert!(
                said.contains("[agents] approvals = \"off\"") && said.contains("in its own mode"),
                "{answer}"
            );
            assert!(std::fs::read_dir(&dir).expect("the directory").next().is_none(), "no agent ran there");
            return Refused;
        }
        assert_eq!(status, 200, "{agent} {permission:?}: {answer}");
        let modes = modes_told(&dir).await;
        if permission.is_none() {
            assert_eq!(answer["permissionSource"], "default", "{answer}");
            assert_eq!(answer["permission"].as_str(), modes.first().map(String::as_str), "{answer}");
        }
        Start::Told(modes)
    }
}

/// The modes the agent in `dir` was told to switch to before its first message.
async fn modes_told(dir: &Path) -> Vec<String> {
    let calls = || -> Vec<Value> {
        let log = std::fs::read_to_string(dir.join("agent-calls.jsonl")).unwrap_or_default();
        log.lines().filter_map(|line| serde_json::from_str(line).ok()).collect()
    };
    common::wait_for("the first message", Duration::from_secs(10), || {
        calls().iter().any(|call| call["method"] == "session/prompt")
    })
    .await;
    calls()
        .iter()
        .filter_map(|call| match call["method"].as_str()? {
            "session/set_config_option" if call["params"]["configId"] == "mode" => call["params"]["value"].as_str(),
            "session/set_mode" => call["params"]["modeId"].as_str(),
            _ => None,
        })
        .map(str::to_owned)
        .collect()
}

#[tokio::test]
async fn while_off_an_acp_agent_stays_in_the_mode_it_starts_in() {
    let agents = Agents::with_approvals("off").await;
    agents.add_all().await;
    for (agent, permission, became) in [
        ("asks", None, told(&[])),
        ("asks", Some("ask"), told(&[])),
        ("asks", Some("auto"), Refused),
        ("asks", Some(" auto "), Refused),
        ("asks", Some("Ask"), Refused),
        ("asks", Some("yolo"), Refused),
        ("asks", Some("unheard-of"), Refused),
        ("asks-legacy", None, told(&[])),
        ("asks-legacy", Some("ask"), told(&[])),
        ("asks-legacy", Some("auto"), Refused),
        ("no-auto", None, told(&[])),
        ("no-auto", Some("safe"), told(&[])),
        ("no-auto", Some("auto"), Refused),
        ("no-auto", Some("yolo"), Refused),
        ("starts-in-auto", None, told(&[])),
        ("starts-in-auto", Some("auto"), told(&[])),
        ("starts-in-auto", Some("AUTO"), Refused),
        ("starts-in-auto", Some("ask"), Refused),
        // Its own settings skip the checks: that is how it starts, but nobody
        // may ask for it by name.
        ("starts-in-yolo", None, told(&[])),
        ("starts-in-yolo", Some("yolo"), Refused),
        ("starts-in-yolo", Some("ask"), Refused),
        ("elsewhere", None, told(&[])),
        ("elsewhere", Some("ask"), Refused),
        ("elsewhere", Some("auto"), Refused),
        ("no-modes", None, told(&[])),
        ("no-modes", Some("auto"), Refused),
        ("not-there", Some("ask"), Refused),
        ("not-there", Some("auto"), Refused),
    ] {
        assert_eq!(agents.start(agent, permission).await, became, "{agent} {permission:?}");
    }
    agents.server.spawned.kill().await;
}

/// A person who takes the agent out of `auto` in its own settings need not
/// restart Droppen for that.
#[tokio::test]
async fn while_off_the_agent_is_asked_each_time_what_it_starts_in() {
    let agents = Agents::with_approvals("off").await;
    let setting = agents.home.path().join("starts-in");
    let wrapper = agents.home.path().join("wrapper");
    let run = format!(
        "#!/bin/sh\nFAKE_AGENT_STARTS_IN=$(cat '{}') exec '{}' \"$@\"\n",
        setting.display(),
        agents.program.display()
    );
    program(&wrapper, &run);
    agents.add("set", &wrapper, "FAKE_AGENT_MODES=ask,auto").await;

    std::fs::write(&setting, "auto").expect("the setting");
    assert_eq!(agents.start("set", Some("auto")).await, told(&[]));
    std::fs::write(&setting, "ask").expect("the setting");
    assert_eq!(agents.start("set", Some("auto")).await, Refused);
    assert_eq!(agents.start("set", Some("ask")).await, told(&[]));
    agents.server.spawned.kill().await;
}

/// The switch is about what a session starts. A schedule goes on as it did.
#[tokio::test]
async fn while_off_a_schedule_still_starts_an_acp_agent_in_its_auto() {
    let agents = Agents::with_approvals("off").await;
    agents.add_all().await;
    let dir = agents.directory();
    let schedule = json!({
        "trigger": {"cron": "0 4 1 1 *"},
        "action": {"source": "acp", "acpAgent": "asks", "cwd": dir.to_string_lossy(), "prompt": "hello"},
    });
    let (status, created) = agents.server.as_boss("POST", "/api/agents/schedules", Some(&schedule)).await;
    assert_eq!(status, 200, "{created}");
    let run = format!("/api/agents/schedules/{}/run", created["id"].as_str().expect("an id"));
    let (status, body) = agents.server.as_boss("POST", &run, None).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(modes_told(&dir).await, ["auto"]);
    agents.server.spawned.kill().await;
}

#[tokio::test]
async fn while_on_an_acp_agent_starts_in_any_mode_and_in_auto_when_none_is_named() {
    let agents = Agents::with_approvals("on").await;
    agents.add_all().await;
    for (agent, permission, became) in [
        ("asks", None, told(&["auto"])),
        ("asks", Some("ask"), told(&[])),
        ("asks", Some("auto"), told(&["auto"])),
        ("asks", Some("yolo"), told(&["yolo"])),
        ("asks-legacy", None, told(&["auto"])),
        ("asks-legacy", Some("yolo"), told(&["yolo"])),
        ("no-auto", None, told(&[])),
        ("no-auto", Some("safe"), told(&[])),
        ("starts-in-auto", Some("ask"), told(&["ask"])),
        ("starts-in-yolo", None, told(&[])),
        ("starts-in-yolo", Some("yolo"), told(&[])),
        ("no-modes", None, told(&[])),
    ] {
        assert_eq!(agents.start(agent, permission).await, became, "{agent} {permission:?}");
    }
    agents.server.spawned.kill().await;
}
