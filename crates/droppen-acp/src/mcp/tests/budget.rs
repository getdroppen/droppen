//! How long opening a session with extra MCP servers takes at worst, with the
//! limits scaled down from the providers' minutes to a second or so: the
//! extra servers' allowance ([`open_timeout`]) bounds the first process —
//! `initialize` and every try, refused or out of time — and a try out of time
//! gives a second process its whole start on top. What a caller waiting for
//! a session to open has to allow for is the sum,
//! [`droppen_provider::agent_open_budget`].

use std::time::Instant;

use super::*;

/// A stand-in agent whose first process takes `INIT_DELAY` seconds to answer
/// `initialize`, and whose `session/new` with servers hangs
/// (`WITH_SERVERS=hang`) or is refused after `REFUSE_AFTER` seconds
/// (`WITH_SERVERS=refuse`); without servers it answers after `WITHOUT_DELAY`
/// seconds. Each `session/new` is written to `calls.jsonl`.
const AGENT: &str = r#"#!/usr/bin/env python3
import json, os, sys, time
first = not os.path.exists("started")
open("started", "a").close()
env = lambda name: float(os.environ.get(name, "0"))
def log(entry):
    with open("calls.jsonl", "a") as out:
        out.write(json.dumps(entry) + "\n")
def answer(reply):
    sys.stdout.write(json.dumps(reply) + "\n")
    sys.stdout.flush()
for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    msg = json.loads(raw)
    method, req_id = msg.get("method"), msg.get("id")
    if method == "initialize":
        time.sleep(env("INIT_DELAY") if first else 0)
        answer({"jsonrpc": "2.0", "id": req_id, "result": {"protocolVersion": 1, "agentCapabilities": {"loadSession": True}}})
    elif method == "session/new":
        servers = msg.get("params", {}).get("mcpServers", [])
        log({"pid": os.getpid(), "servers": len(servers)})
        mode = os.environ.get("WITH_SERVERS", "")
        if servers and mode == "hang":
            time.sleep(600)
        elif servers and mode == "refuse":
            time.sleep(env("REFUSE_AFTER"))
            answer({"jsonrpc": "2.0", "id": req_id, "error": {"code": -32603, "message": "internal error"}})
        else:
            time.sleep(env("WITHOUT_DELAY"))
            answer({"jsonrpc": "2.0", "id": req_id, "result": {"sessionId": "native-session"}})
"#;

/// The stand-in in a directory of its own, started with `env`.
struct Stand {
    dir: tempfile::TempDir,
    launches: Arc<AtomicUsize>,
    env: Vec<(&'static str, &'static str)>,
}

impl Stand {
    fn new(env: &[(&'static str, &'static str)]) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let script = dir.path().join("agent");
        std::fs::write(&script, AGENT).expect("write the agent");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        Self {
            dir,
            launches: Arc::new(AtomicUsize::new(0)),
            env: env.to_vec(),
        }
    }

    /// Start the stand-in, as a provider's `restart` does.
    async fn launch(&self) -> Result<StartedAcp, InjectError> {
        self.launches.fetch_add(1, Ordering::SeqCst);
        let mut base_env = clean_env_bare();
        for (name, value) in &self.env {
            base_env.insert((*name).to_string(), (*value).to_string());
        }
        let program = self.dir.path().join("agent");
        launch_acp(LaunchSpec {
            label: "test-agent",
            program: program.to_str().expect("utf8"),
            args: &[],
            workdir: self.dir.path(),
            base_env,
            fallback_env: None,
            not_found_error: None,
            install_hint: None,
            guard: FsGuard::of(&Paths::new(self.dir.path().to_path_buf())),
        })
        .await
    }

    /// Open a new session with one extra server, tries of `try_timeout` and
    /// starts of `start_timeout`: the outcome, and how long it took.
    async fn open(&self, try_timeout: Duration, start_timeout: Duration) -> (Result<conn::Opened, InjectError>, Duration) {
        let started = self.launch().await.expect("the first process");
        let request = OpenRequest {
            agent_id: "fake",
            agent_name: "Fake",
            workdir: self.dir.path(),
            reopen: None,
            mcp_servers: Vec::new(),
            extra: ExtraMcp {
                servers: vec![StdioMcpServer {
                    name: "slow-mcp".into(),
                    command: PathBuf::from("/bin/true"),
                    args: Vec::new(),
                    env: Vec::new(),
                }],
                lease: None,
            },
        };
        let began = Instant::now();
        let outcome = open_with_extra(started, request, try_timeout, start_timeout, || self.launch(), str::to_owned).await;
        let took = began.elapsed();
        let opened = match outcome {
            Ok((started, opened)) => {
                started.end().await;
                Ok(opened)
            }
            Err(error) => Err(error),
        };
        (opened, took)
    }

    /// How many servers each `session/new` was sent, and by which process.
    fn calls(&self) -> Vec<(u64, u64)> {
        std::fs::read_to_string(self.dir.path().join("calls.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).expect("json"))
            .map(|call| (call["pid"].as_u64().expect("pid"), call["servers"].as_u64().expect("servers")))
            .collect()
    }
}

/// The worst an opening that ends well can take: `initialize` slow, the try
/// with the extra server out of time just inside the allowance, and the
/// second process slow too. The whole outlasts the allowance, which bounds
/// the first process only, and stays inside the budget.
#[tokio::test]
async fn the_worst_opening_outlasts_the_extra_servers_allowance_and_stays_inside_its_budget() {
    let (try_timeout, start_timeout) = (Duration::from_millis(1_200), Duration::from_secs(5));
    let stand = Stand::new(&[("INIT_DELAY", "1.6"), ("WITH_SERVERS", "hang"), ("WITHOUT_DELAY", "2.4")]);
    let (opened, took) = stand.open(try_timeout, start_timeout).await;

    let opened = opened.expect("opened on the second process");
    assert_eq!(opened.dropped, ["slow-mcp"]);
    assert_eq!(stand.launches.load(Ordering::SeqCst), 2, "a second process for the try out of time");
    let allowance = open_timeout(&["slow-mcp"], try_timeout, start_timeout);
    assert!(took > allowance, "{took:?} is past the allowance of {allowance:?}");
    let budget = droppen_provider::agent_open_budget(try_timeout, start_timeout);
    assert!(took < budget, "{took:?} is inside the budget of {budget:?}");
}

/// An `initialize` that never answers takes the whole allowance, the extra
/// servers' tries' time with it, and the opening ends there: no second
/// process for it.
#[tokio::test]
async fn a_slow_initialize_is_counted_against_the_allowance_and_ends_the_opening_there() {
    let (try_timeout, start_timeout) = (Duration::from_millis(300), Duration::from_millis(600));
    let stand = Stand::new(&[("INIT_DELAY", "30"), ("WITH_SERVERS", "hang")]);
    let (opened, took) = stand.open(try_timeout, start_timeout).await;

    let Err(error) = opened else {
        panic!("opened without initializing");
    };
    assert!(error.to_string().contains("Fake did not open the session in time"), "{error}");
    assert_eq!(stand.launches.load(Ordering::SeqCst), 1);
    assert!(stand.calls().is_empty(), "no session was asked for");
    let allowance = open_timeout(&["slow-mcp"], try_timeout, start_timeout);
    assert!(took >= allowance, "{took:?} is the whole allowance of {allowance:?}");
    let budget = droppen_provider::agent_open_budget(try_timeout, start_timeout);
    assert!(took < budget, "{took:?} is inside the budget of {budget:?}");
}

/// Refused tries are made again on the same process, inside the allowance:
/// once more as they were, then without the extra server, which opens.
#[tokio::test]
async fn refused_tries_are_made_again_inside_the_allowance() {
    let (try_timeout, start_timeout) = (Duration::from_secs(1), Duration::from_secs(2));
    let stand = Stand::new(&[("WITH_SERVERS", "refuse"), ("REFUSE_AFTER", "0.6"), ("WITHOUT_DELAY", "1")]);
    let (opened, took) = stand.open(try_timeout, start_timeout).await;

    let opened = opened.expect("opened without the server");
    assert_eq!(opened.dropped, ["slow-mcp"]);
    assert_eq!(stand.launches.load(Ordering::SeqCst), 1, "one process throughout");
    let calls = stand.calls();
    assert_eq!(calls.iter().map(|(_, servers)| *servers).collect::<Vec<_>>(), [1, 1, 0]);
    assert!(calls.iter().all(|(pid, _)| *pid == calls[0].0), "{calls:?}");
    assert!(took > Duration::from_millis(2_200), "two refusals and a slow opening: {took:?}");
    let allowance = open_timeout(&["slow-mcp"], try_timeout, start_timeout);
    assert!(took < allowance, "{took:?} is inside the allowance of {allowance:?}");
}

/// A try out of time, and a second process that cannot open the session
/// either in its start: the opening fails once that start is over, inside
/// the budget.
#[tokio::test]
async fn an_opening_that_fails_on_both_processes_ends_inside_its_budget() {
    let (try_timeout, start_timeout) = (Duration::from_millis(300), Duration::from_millis(600));
    let stand = Stand::new(&[("WITH_SERVERS", "hang"), ("WITHOUT_DELAY", "30")]);
    let (opened, took) = stand.open(try_timeout, start_timeout).await;

    let Err(error) = opened else {
        panic!("opened, though the second process ran out of time too");
    };
    assert!(error.to_string().contains("Fake did not open the session in time"), "{error}");
    assert_eq!(stand.launches.load(Ordering::SeqCst), 2);
    assert!(took >= try_timeout + start_timeout, "the try's time and the whole start: {took:?}");
    let budget = droppen_provider::agent_open_budget(try_timeout, start_timeout);
    assert!(took < budget, "{took:?} is inside the budget of {budget:?}");
}
