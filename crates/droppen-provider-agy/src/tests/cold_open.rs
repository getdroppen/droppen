//! A session reopened for a message holds the spawn gate only to take its
//! place: Antigravity is started and the session reloaded outside it, so a
//! reload that takes minutes holds up no other start — another CLI's, or an
//! ACP agent's. The message that reopens the session runs first, one sent
//! meanwhile runs after it, an archive finds the session starting or that
//! message on its way, a stop stops that message's turn, and a reopen given
//! up on leaves nothing behind. A new session's start holds the gate as
//! briefly.

use droppen_provider::{InjectError, Sent};

use super::*;
use crate::AgyRuns;

/// An Antigravity session whose process ended after its first turn: the next
/// message reopens it with `session/load`.
struct Cold {
    providers: Arc<ProviderRegistry>,
    id: String,
    work: PathBuf,
    log: PathBuf,
    _home: tempfile::TempDir,
    _agy: crate::testing::AgyBinGuard,
}

impl Cold {
    async fn new() -> Self {
        Self::on_accounts(&[]).await.0
    }

    /// As [`Cold::new`], with an Antigravity account made for each of
    /// `names`, and their ids; the session's first turn runs on the first.
    async fn on_accounts(names: &[&str]) -> (Self, Vec<String>) {
        Self::with_accounts(names, true).await
    }

    /// As [`Cold::on_accounts`], with the first turn on the machine's own
    /// login: the session is bound to none of the accounts, and none is the
    /// machine's.
    async fn on_its_own_login(names: &[&str]) -> (Self, Vec<String>) {
        Self::with_accounts(names, false).await
    }

    async fn with_accounts(names: &[&str], first_on_the_first: bool) -> (Self, Vec<String>) {
        let home = tempfile::tempdir().expect("tempdir");
        let bin = home.path().join("bin");
        let work = home.path().join("work");
        std::fs::create_dir_all(&bin).expect("bin");
        std::fs::create_dir_all(&work).expect("work");
        let log = home.path().join("agy-log.jsonl");
        let (_paths, accounts, providers) = setup_agy_providers(home.path());
        let mut ids = Vec::new();
        for name in names {
            let account = accounts
                .create(name, AccountProvider::Agy, Credential::NativeLogin)
                .await
                .expect("an account");
            ids.push(account.id);
        }
        let agy_bin = install_fake_agy(&bin, &log, None);
        let agy = crate::testing::AgyBinGuard::for_home(home.path(), &agy_bin);
        let work_str = work.to_string_lossy().into_owned();
        let mut first = SendOptions::default();
        match ids.first() {
            Some(account) if first_on_the_first => first.account = AccountChoice::Account(account.clone()),
            Some(_) => first.account = AccountChoice::Local,
            None => {}
        }
        let id = providers
            .provider::<Agy>()
            .expect("agy provider")
            .run()
            .start(
                providers.gate(),
                StartAt {
                    cwd: &work_str,
                    text: "first turn",
                    options: &first,
                },
            )
            .await
            .expect("started");
        wait_turn_done(&providers, &id, 1, &log).await;
        let cold = Self {
            providers,
            id,
            work,
            log,
            _home: home,
            _agy: agy,
        };
        cold.runs().handle_for_test(&cold.id).expect("its process").shutdown().await;
        until("the process to go", || cold.agy().run().resident(&cold.id).is_none()).await;
        (cold, ids)
    }

    fn agy(&self) -> &Agy {
        self.providers.provider::<Agy>().expect("agy provider")
    }

    fn runs(&self) -> &Arc<AgyRuns> {
        &self.agy().runs
    }

    /// Send `text` to the session on a task of its own.
    fn send(&self, text: &str) -> tokio::task::JoinHandle<Result<Sent, InjectError>> {
        self.send_with(text, SendOptions::default())
    }

    /// As [`Cold::send`], on `account`.
    fn send_on(&self, account: &str, text: &str) -> tokio::task::JoinHandle<Result<Sent, InjectError>> {
        let options = SendOptions {
            account: AccountChoice::Account(account.to_string()),
            ..SendOptions::default()
        };
        self.send_with(text, options)
    }

    fn send_with(&self, text: &str, options: SendOptions) -> tokio::task::JoinHandle<Result<Sent, InjectError>> {
        let (providers, id, text) = (self.providers.clone(), self.id.clone(), text.to_string());
        tokio::spawn(async move {
            let to = SendTo {
                id: &id,
                text: &text,
                cwd: None,
                options: &options,
            };
            providers.provider::<Agy>().expect("agy provider").run().send(providers.gate(), to).await
        })
    }

    /// Start a new session in the same directory, with `text` its first
    /// message, on a task of its own.
    fn start(&self, text: &str) -> tokio::task::JoinHandle<Result<String, InjectError>> {
        let (providers, cwd, text) = (self.providers.clone(), self.work.to_string_lossy().into_owned(), text.to_string());
        tokio::spawn(async move {
            let at = StartAt {
                cwd: &cwd,
                text: &text,
                options: &SendOptions::default(),
            };
            providers.provider::<Agy>().expect("agy provider").run().start(providers.gate(), at).await
        })
    }

    /// Hold the fake agy's `session/new` until [`Cold::release_new`].
    fn hold_new(&self) {
        std::fs::write(self.work.join("hold_new"), "1").expect("held");
    }

    fn release_new(&self) {
        std::fs::remove_file(self.work.join("hold_new")).expect("released");
    }

    /// The `session/new`s the fake agy was sent, in order.
    fn news(&self) -> Vec<serde_json::Value> {
        read_open_events(&self.log)
            .into_iter()
            .filter(|open| open["method"] == "session/new")
            .collect()
    }

    /// Hold the fake agy's `session/load` until [`Cold::release_load`].
    fn hold_load(&self) {
        std::fs::write(self.work.join("hold_load"), "1").expect("held");
    }

    fn release_load(&self) {
        std::fs::remove_file(self.work.join("hold_load")).expect("released");
    }

    /// End the fake agy's turns on a prompt with `HOLD_TURN` in it.
    fn release_turn(&self) {
        std::fs::write(self.work.join("release_turn"), "1").expect("released");
    }

    /// How many steps of a spawn are noted so far, the first of them the
    /// session's own start in [`Self::new`]: what is done after is read from
    /// there on ([`Self::placed_since`]).
    fn steps_so_far(&self) -> usize {
        self.runs().host.steps().len()
    }

    /// Each place a session took since `from` steps were noted, as whether
    /// the gate was held as it was taken.
    fn placed_since(&self, from: usize) -> Vec<bool> {
        self.runs().host.steps()[from..]
            .iter()
            .filter(|step| step.what == "agent placeholder")
            .map(|step| step.gate)
            .collect()
    }

    /// Whether a message sent to the session's handle is in its line.
    fn handed_over(&self) -> bool {
        self.runs().host.steps().iter().any(|step| step.what == "agent message handed over")
    }

    /// The `session/load`s the fake agy was sent, in order.
    fn loads(&self) -> Vec<serde_json::Value> {
        read_open_events(&self.log)
            .into_iter()
            .filter(|open| open["method"] == "session/load")
            .collect()
    }

    /// The prompts the fake agy ran, in order.
    fn prompts(&self) -> Vec<String> {
        self.prompted()
            .iter()
            .map(|entry| entry["text"].as_str().unwrap_or_default().to_string())
            .collect()
    }

    /// The fake agy's log entries of the prompts it ran, in order: each
    /// with its text, native session and Gemini directory.
    fn prompted(&self) -> Vec<serde_json::Value> {
        std::fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .filter(|entry| entry["cmd"] == "prompt")
            .collect()
    }
}

/// Wait for `what` to hold, polling.
async fn until(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while !condition() {
        assert!(std::time::Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Wait for `pid` to be gone: no process, or a zombie.
async fn gone(pid: u32) {
    let zombie = || {
        std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()
            .and_then(|stat| stat.rsplit_once(')').map(|(_, rest)| rest.trim_start().starts_with('Z')))
            .unwrap_or(false)
    };
    until(&format!("{pid} to go"), || !droppen_base::procs::alive(pid) || zombie()).await;
}

/// While Antigravity reloads the session the gate is free: another start
/// takes it at once. The session reads as starting, an archive is refused,
/// and a second message goes behind the one that reopened the session rather
/// than starting another reload. Once the reload is done, an archive finds
/// the first message on its way; both run, in the order they were sent, on
/// the one process.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cold_resume_holds_the_spawn_gate_only_to_take_the_sessions_place() {
    let cold = Cold::new().await;
    cold.hold_load();
    let before = cold.steps_so_far();
    let first = cold.send("HOLD_TURN after a while");
    until("session/load", || cold.loads().len() == 1).await;

    let other_start = tokio::time::timeout(Duration::from_secs(1), cold.providers.gate().permit())
        .await
        .expect("another start takes the gate while the session reloads");
    drop(other_start);
    assert_eq!(
        cold.placed_since(before),
        [true],
        "the place is taken once, under the gate: {:?}",
        &cold.runs().host.steps()[before..]
    );
    assert_eq!(
        cold.agy().run().resident(&cold.id).map(|state| state.phase),
        Some(droppen_provider::Phase::Starting)
    );
    let refused = cold
        .agy()
        .run()
        .archive(cold.providers.gate(), &cold.id)
        .await
        .expect_err("starting, so not archived");
    assert!(refused.contains("in progress"), "{refused}");
    let second = cold.send("and another");
    until("the second message to be in line", || cold.handed_over()).await;
    assert!(!second.is_finished(), "no driver answers it while the session reloads");

    cold.release_load();
    // The first message holds its turn: whenever the archive comes, it finds
    // that message on its way, or running.
    let refused = cold
        .agy()
        .run()
        .archive(cold.providers.gate(), &cold.id)
        .await
        .expect_err("a message is on its way, so not archived");
    assert!(refused.contains("in progress"), "{refused}");
    cold.release_turn();
    for send in [first, second] {
        tokio::time::timeout(Duration::from_secs(20), send)
            .await
            .expect("in time")
            .expect("joined")
            .expect("taken");
    }
    until("both turns", || cold.prompts().len() == 3).await;
    assert_eq!(
        cold.prompts(),
        ["first turn", "HOLD_TURN after a while", "and another"],
        "in the order they were sent"
    );
    let loads = cold.loads();
    assert_eq!(loads.len(), 1, "one reload for both: {loads:?}");
}

/// A stop asked for while the session reloads stops the turn of the message
/// that reopens it, once that turn starts; here Antigravity, which does not
/// stop on `session/cancel`, is ended for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_while_a_session_reopens_stops_the_turn_of_the_message_that_reopens_it() {
    let cold = Cold::new().await;
    cold.hold_load();
    let first = cold.send("HOLD_TURN stop me");
    until("session/load", || cold.loads().len() == 1).await;
    assert!(cold.agy().run().interrupt(&cold.id), "a stop for a session starting is taken");

    cold.release_load();
    tokio::time::timeout(Duration::from_secs(20), first)
        .await
        .expect("in time")
        .expect("joined")
        .expect("taken");
    let transcript = crate::sessions::store(&cold.runs().host.paths)
        .locate_flat(&cold.id)
        .await
        .expect("its transcript");
    // Well before the fake agy's held turn ends by itself, 15 s on.
    let stopped = tokio::time::timeout(Duration::from_secs(8), async {
        while !std::fs::read_to_string(&transcript)
            .unwrap_or_default()
            .contains("did not stop after cancel; terminated")
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    cold.release_turn();
    assert!(stopped.is_ok(), "the stop ended the first turn");
    assert_eq!(cold.prompts(), ["first turn", "HOLD_TURN stop me"]);
}

/// Once the session has reloaded, its driver takes the message that reopened
/// it from the line it waited in. Until it has, the session still reads as
/// starting: an archive is refused, and a stop is taken, for that message's
/// turn. The message itself is taken as the one the session started for, not
/// as one queued behind it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_reopened_reads_as_starting_until_its_driver_takes_the_first_message() {
    let cold = Cold::new().await;
    let hold = cold.runs().hold_driver_starts();
    cold.hold_load();
    let first = cold.send("HOLD_TURN taken over");
    until("session/load", || cold.loads().len() == 1).await;
    cold.release_load();
    until("the driver to start", || hold.waiting() == 1).await;

    assert_eq!(
        cold.agy().run().resident(&cold.id).map(|state| state.phase),
        Some(droppen_provider::Phase::Starting),
        "not idle while the first message waits for its driver"
    );
    let refused = cold
        .agy()
        .run()
        .archive(cold.providers.gate(), &cold.id)
        .await
        .expect_err("starting, so not archived");
    assert!(refused.contains("in progress"), "{refused}");
    assert!(cold.agy().run().interrupt(&cold.id), "a stop is taken");

    hold.release();
    let sent = tokio::time::timeout(Duration::from_secs(20), first)
        .await
        .expect("in time")
        .expect("joined")
        .expect("taken");
    assert!(!sent.queued, "the message the session started for runs at once: {sent:?}");
    let transcript = crate::sessions::store(&cold.runs().host.paths)
        .locate_flat(&cold.id)
        .await
        .expect("its transcript");
    // Well before the fake agy's held turn ends by itself, 15 s on.
    let stopped = tokio::time::timeout(Duration::from_secs(8), async {
        while !std::fs::read_to_string(&transcript)
            .unwrap_or_default()
            .contains("did not stop after cancel; terminated")
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    cold.release_turn();
    assert!(stopped.is_ok(), "the stop ended the first turn");
    assert_eq!(cold.prompts(), ["first turn", "HOLD_TURN taken over"]);
}

/// A message sent on another account while the session reloads binds the
/// session to it, but takes nothing from the message that reopens it: that
/// one runs on the account the session reopened on, in the session reloaded.
/// The switch to the other account comes after it, for the other message.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_on_another_account_sent_while_a_session_reopens_runs_after_the_first_on_its_own() {
    let (cold, accounts) = Cold::on_accounts(&["Account X", "Account Y"]).await;
    let (x, y) = (&accounts[0], &accounts[1]);
    cold.hold_load();
    let first = cold.send("HOLD_TURN on the account it reopened on");
    until("session/load", || cold.loads().len() == 1).await;
    let loaded = cold.loads()[0].clone();
    assert!(loaded["gemini_dir"].as_str().unwrap_or_default().contains(x.as_str()), "{loaded}");
    let second = cold.send_on(y, "on another account");
    until("the second message to be in line", || cold.handed_over()).await;

    cold.release_load();
    cold.release_turn();
    for send in [first, second] {
        tokio::time::timeout(Duration::from_secs(20), send)
            .await
            .expect("in time")
            .expect("joined")
            .expect("taken");
    }
    until("both turns", || cold.prompts().len() == 3).await;
    let prompted = cold.prompted();
    let (reopening, other) = (&prompted[1], &prompted[2]);
    assert_eq!(reopening["text"], "HOLD_TURN on the account it reopened on", "{prompted:?}");
    assert!(reopening["gemini_dir"].as_str().unwrap_or_default().contains(x.as_str()), "{reopening}");
    assert_eq!(reopening["sid"], loaded["sid"], "in the session reloaded: {reopening}");
    assert_eq!(other["text"], "on another account", "{prompted:?}");
    assert!(other["gemini_dir"].as_str().unwrap_or_default().contains(y.as_str()), "{other}");
    assert_ne!(other["sid"], loaded["sid"], "in a session of the other account's: {other}");
    assert_eq!(cold.loads().len(), 1, "one reload");

    let transcript = crate::sessions::store(&cold.runs().host.paths)
        .locate_flat(&cold.id)
        .await
        .expect("its transcript");
    let lines: Vec<serde_json::Value> = std::fs::read_to_string(&transcript)
        .expect("readable")
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    let at = |what: &dyn Fn(&serde_json::Value) -> bool| lines.iter().position(|line| what(line));
    let switch = at(&|line| line["type"] == "session_switch").expect("a switch");
    let first_text = at(&|line| line["type"] == "user" && line["text"] == "HOLD_TURN on the account it reopened on").expect("its message");
    let other_text = at(&|line| line["type"] == "user" && line["text"] == "on another account").expect("the other's");
    assert!(first_text < switch && switch < other_text, "the switch comes between them: {lines:?}");
    assert_eq!(lines[switch]["accountId"], y.as_str(), "{}", lines[switch]);
}

/// The same for a session on the machine's own login, which no account
/// names: the message that reopens it runs on that login, in the session
/// reloaded, though a message sent meanwhile binds the session to an account.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_on_an_account_sent_while_a_session_on_its_own_login_reopens_runs_after_the_first_on_its_own() {
    let (cold, accounts) = Cold::on_its_own_login(&["Account Y"]).await;
    let y = &accounts[0];
    cold.hold_load();
    let first = cold.send("HOLD_TURN on the login it reopened on");
    until("session/load", || cold.loads().len() == 1).await;
    let loaded = cold.loads()[0].clone();
    assert!(!loaded["gemini_dir"].as_str().unwrap_or_default().contains(y.as_str()), "{loaded}");
    let second = cold.send_on(y, "on an account");
    until("the second message to be in line", || cold.handed_over()).await;

    cold.release_load();
    cold.release_turn();
    for send in [first, second] {
        tokio::time::timeout(Duration::from_secs(20), send)
            .await
            .expect("in time")
            .expect("joined")
            .expect("taken");
    }
    until("both turns", || cold.prompts().len() == 3).await;
    let prompted = cold.prompted();
    let (reopening, other) = (&prompted[1], &prompted[2]);
    assert_eq!(reopening["text"], "HOLD_TURN on the login it reopened on", "{prompted:?}");
    assert_eq!(reopening["gemini_dir"], loaded["gemini_dir"], "on the login it reopened on: {reopening}");
    assert_eq!(reopening["sid"], loaded["sid"], "in the session reloaded: {reopening}");
    assert_eq!(other["text"], "on an account", "{prompted:?}");
    assert!(other["gemini_dir"].as_str().unwrap_or_default().contains(y.as_str()), "{other}");
    assert_ne!(other["sid"], loaded["sid"], "in a session of the account's: {other}");
    assert_eq!(cold.loads().len(), 1, "one reload");
}

/// A new session's start holds the gate only to take the session's place,
/// with its first message in it: while Antigravity opens the session, which
/// can take minutes, another start takes the gate at once, and another
/// session is reopened, sent to and archived. Once the session is open its
/// first message runs, in the native session opened, and the start answers
/// with the session.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_start_holds_the_spawn_gate_only_to_take_the_new_sessions_place() {
    let cold = Cold::new().await;
    cold.hold_new();
    let before = cold.steps_so_far();
    let start = cold.start("HOLD_TURN in a new session");
    until("the new session's session/new", || cold.news().len() == 2).await;

    let other_start = tokio::time::timeout(Duration::from_secs(1), cold.providers.gate().permit())
        .await
        .expect("another start takes the gate while the new session opens");
    drop(other_start);
    assert_eq!(
        cold.placed_since(before),
        [true],
        "the new session's place is taken once, under the gate: {:?}",
        &cold.runs().host.steps()[before..]
    );
    tokio::time::timeout(Duration::from_secs(20), cold.send("to the session already there"))
        .await
        .expect("another session is sent to while the new one opens")
        .expect("joined")
        .expect("taken");
    until("its turn", || cold.prompts().len() == 2).await;
    until("the other session to be idle", || {
        cold.agy()
            .run()
            .resident(&cold.id)
            .is_some_and(|state| state.phase == droppen_provider::Phase::Idle)
    })
    .await;
    tokio::time::timeout(Duration::from_secs(20), cold.agy().run().archive(cold.providers.gate(), &cold.id))
        .await
        .expect("another session is archived while the new one opens")
        .expect("archived");
    assert!(!start.is_finished(), "the new session is still opening");

    cold.release_new();
    cold.release_turn();
    let started = tokio::time::timeout(Duration::from_secs(20), start)
        .await
        .expect("in time")
        .expect("joined")
        .expect("started");
    assert_ne!(started, cold.id);
    until("the new session's turn", || cold.prompts().len() == 3).await;
    let prompted = cold.prompted();
    assert_eq!(prompted[2]["text"], "HOLD_TURN in a new session", "{prompted:?}");
    assert_eq!(prompted[2]["sid"], cold.news()[1]["sid"], "in the native session opened: {prompted:?}");
}

/// A cold resume whose sender is given up on before the reload is done takes
/// its place with it, and the process it started: nothing is left starting,
/// and the next message reopens the session afresh.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cold_resume_given_up_on_leaves_nothing_behind() {
    let cold = Cold::new().await;
    cold.hold_load();
    let send = cold.send("given up on");
    until("session/load", || cold.loads().len() == 1).await;
    let pid = cold.loads()[0]["pid"].as_u64().expect("pid");
    send.abort();
    assert!(send.await.expect_err("given up on").is_cancelled());

    assert!(cold.agy().run().resident(&cold.id).is_none(), "no place is left");
    gone(u32::try_from(pid).expect("a pid")).await;
    drop(
        tokio::time::timeout(Duration::from_secs(1), cold.providers.gate().permit())
            .await
            .expect("the gate is free"),
    );

    cold.release_load();
    tokio::time::timeout(Duration::from_secs(20), cold.send("once more"))
        .await
        .expect("in time")
        .expect("joined")
        .expect("taken");
    until("the turn", || cold.prompts().len() == 2).await;
    assert_eq!(cold.loads().len(), 2, "reopened afresh");
}
