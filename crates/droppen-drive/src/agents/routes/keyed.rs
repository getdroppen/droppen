//! Cross-session sends under an idempotency key (`POST /api/agents/send`).
//!
//! A caller that gives up on a send — an MCP client whose wait ran out while
//! the target's agent was still opening its session — cannot tell whether
//! the message went. Made again under the same key, the send is answered as
//! the first was: it waits for the first if that is still under way, and
//! replays its answer, marked `duplicate`, once it is in. Nothing is
//! delivered twice. A refusal is forgotten as it is made, so the next send
//! under its key is a fresh one, as an idempotent message's is
//! ([`crate::idempotent`]).
//!
//! A send under way is kept however long it takes; its answer, for
//! [`KEEP_FOR`] once it is in, the oldest going first past [`MAX_KEPT`]. What
//! was sent where is kept as a digest ([`fingerprint`]), not as the message.
//!
//! In memory: a key is its caller's own, and the send made again under it
//! comes while the server that made the first runs. A person's message ids
//! are kept with the session's receipts, which its feed carries and which
//! outlive the server; these are neither.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::future::{BoxFuture, FutureExt, Shared};
use gotcha::axum::http::StatusCode;
use tokio::sync::oneshot;
// The runtime's clock, which a test can move on.
use tokio::time::Instant;

use droppen_http::error::ApiError;

use super::types::SendAgentMessageResponse;

/// What a send answers.
type Answer = Result<SendAgentMessageResponse, ApiError>;

/// How long a send's answer is kept, from when it came in, for one made
/// again: longer than its caller waits for it
/// ([`droppen_provider::AGENT_OPEN_BUDGET`] and a little), so a send made
/// again once the caller gave up finds it.
const KEEP_FOR: Duration = Duration::from_secs(60 * 60);

/// How many answers are kept at most; past it the oldest go first.
const MAX_KEPT: usize = 4096;

/// How many sends under a key may be under way at once; one more is refused
/// until one of them ends. Never reached by sends a pair's rate limit lets
/// through, short of thousands of sessions.
const MAX_RUNNING: usize = 1024;

/// The `error` a key used for another send gets.
pub(crate) const REUSED: &str = "idempotency_key_reused";

/// What a send under a key is of, to tell it from another under the same
/// key: a digest of the target as the caller named it and the message.
pub(crate) fn fingerprint(target: &str, message: &str) -> String {
    droppen_base::text::sha256_hex(format!("{}:{target}\n{message}", target.len()))
}

/// The sends made under a key, by caller and key.
#[derive(Default)]
pub(crate) struct KeyedSends(Arc<Mutex<Sends>>);

struct Sends {
    by_key: HashMap<String, Keyed>,
    /// The sends whose answer is in, by when it came: the oldest first, so
    /// those to forget are at the front.
    done: VecDeque<(Instant, String, u64)>,
    /// How many are under way.
    running: usize,
    /// How many were made, which numbers the next.
    made: u64,
    limits: Limits,
    /// How many sends waited for, or replayed, one made before them.
    #[cfg(test)]
    joined: usize,
}

impl Default for Sends {
    fn default() -> Self {
        Self {
            by_key: HashMap::new(),
            done: VecDeque::new(),
            running: 0,
            made: 0,
            limits: Limits {
                keep_for: KEEP_FOR,
                max_kept: MAX_KEPT,
                max_running: MAX_RUNNING,
            },
            #[cfg(test)]
            joined: 0,
        }
    }
}

struct Limits {
    keep_for: Duration,
    max_kept: usize,
    max_running: usize,
}

/// One send under a key.
struct Keyed {
    /// Which send this is, so that only its own end forgets it.
    entry: u64,
    /// What was sent where ([`fingerprint`]): a key is for one send.
    what: String,
    /// Whether its answer is in.
    done: bool,
    /// Its answer, once it is in.
    answer: Shared<BoxFuture<'static, Answer>>,
}

impl Sends {
    /// Forget the answers kept long enough, and those past the most kept.
    /// Only answers that are in: a send under way is never forgotten.
    fn prune(&mut self, now: Instant) {
        while let Some((at, ..)) = self.done.front() {
            if now.duration_since(*at) < self.limits.keep_for && self.done.len() <= self.limits.max_kept {
                break;
            }
            let Some((_, key, entry)) = self.done.pop_front() else {
                break;
            };
            if self.by_key.get(&key).is_some_and(|send| send.entry == entry) {
                self.by_key.remove(&key);
            }
        }
    }

    /// The answer to wait for, should a send under `key` have been made
    /// already: its own, marked as replayed, or a refusal when it was of
    /// something else.
    fn made_before(&mut self, key: &str, what: &str) -> Option<BoxFuture<'static, Answer>> {
        let send = self.by_key.get(key)?;
        if send.what != what {
            return Some(async { Err(reused()) }.boxed());
        }
        let answer = send.answer.clone();
        #[cfg(test)]
        {
            self.joined += 1;
        }
        Some(
            async move {
                let mut answer = answer.await?;
                answer.duplicate = Some(true);
                Ok(answer)
            }
            .boxed(),
        )
    }
}

impl KeyedSends {
    /// The answer to the send made under `key` already, of `what`, if one
    /// was: as [`KeyedSends::send`] would give it, without making a send of
    /// its own when there is none.
    pub(crate) fn replay(&self, key: &str, what: &str) -> Option<BoxFuture<'static, Answer>> {
        let mut sends = self.0.lock().unwrap_or_else(|e| e.into_inner());
        sends.prune(Instant::now());
        sends.made_before(key, what)
    }

    /// Make the send `deliver` makes, of `what`, under `key`, on a task of its
    /// own; or, when one was made under `key` already, answer as it does.
    pub(crate) async fn send<F>(&self, key: String, what: String, deliver: F) -> Answer
    where
        F: Future<Output = Answer> + Send + 'static,
    {
        let made = {
            let mut sends = self.0.lock().unwrap_or_else(|e| e.into_inner());
            sends.prune(Instant::now());
            if let Some(again) = sends.made_before(&key, &what) {
                Err(again)
            } else if sends.running >= sends.limits.max_running {
                return Err(ApiError::new(
                    StatusCode::TOO_MANY_REQUESTS,
                    "too many sends under an idempotencyKey are under way; try again shortly",
                ));
            } else {
                sends.made += 1;
                sends.running += 1;
                let entry = sends.made;
                let (tx, rx) = oneshot::channel();
                let answer = async move {
                    rx.await
                        .unwrap_or_else(|_| Err(ApiError::internal("failed to deliver cross-session message")))
                }
                .boxed()
                .shared();
                sends.by_key.insert(
                    key.clone(),
                    Keyed {
                        entry,
                        what,
                        done: false,
                        answer: answer.clone(),
                    },
                );
                Ok((answer, entry, tx))
            }
        };
        let (answer, entry, tx) = match made {
            Ok(made) => made,
            Err(again) => return again.await,
        };
        self.start(key, entry, deliver, tx);
        answer.await
    }

    /// Run `deliver`, the send `entry` under `key`, on a task of its own,
    /// whatever becomes of the requests waiting for it, and hand its answer
    /// to `tx`. What it answers is kept, unless it is a refusal, or it never
    /// answers: then it is forgotten. Started once the sends are unlocked, as
    /// a task the runtime refuses is dropped, and forgets its send, at once.
    fn start<F>(&self, key: String, entry: u64, deliver: F, tx: oneshot::Sender<Answer>)
    where
        F: Future<Output = Answer> + Send + 'static,
    {
        let answering = Answering {
            sends: self.0.clone(),
            key,
            entry,
            tx: Some(tx),
        };
        tokio::spawn(async move { answering.answer(deliver.await) });
    }

    /// How many sends waited for, or replayed, one made before them.
    #[cfg(test)]
    pub(crate) fn joined(&self) -> usize {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).joined
    }

    /// What each send kept is of, as kept.
    #[cfg(test)]
    pub(crate) fn kept(&self) -> Vec<String> {
        let sends = self.0.lock().unwrap_or_else(|e| e.into_inner());
        sends.by_key.values().map(|send| send.what.clone()).collect()
    }

    /// Sends that keep at most `max_kept` answers and have at most
    /// `max_running` under way.
    #[cfg(test)]
    pub(crate) fn bounded(max_kept: usize, max_running: usize) -> Self {
        let sends = Sends {
            limits: Limits {
                keep_for: KEEP_FOR,
                max_kept,
                max_running,
            },
            ..Sends::default()
        };
        Self(Arc::new(Mutex::new(sends)))
    }
}

/// Hands a send's answer to those waiting for it. A refusal is forgotten
/// before it is handed over, so the send made again under its key once this
/// one is refused is a fresh one; and so is a send that never answers, as
/// it panicked. An answer that is in is kept from when it came.
struct Answering {
    sends: Arc<Mutex<Sends>>,
    key: String,
    entry: u64,
    tx: Option<oneshot::Sender<Answer>>,
}

impl Answering {
    fn answer(mut self, answer: Answer) {
        self.end(answer.is_ok());
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(answer);
        }
    }

    /// The send is no longer under way: its answer is in, and `kept`, or it
    /// is forgotten.
    fn end(&self, kept: bool) {
        let mut sends = self.sends.lock().unwrap_or_else(|e| e.into_inner());
        sends.running = sends.running.saturating_sub(1);
        let Some(send) = sends.by_key.get_mut(&self.key).filter(|send| send.entry == self.entry) else {
            return;
        };
        if !kept {
            sends.by_key.remove(&self.key);
            return;
        }
        send.done = true;
        let now = Instant::now();
        sends.done.push_back((now, self.key.clone(), self.entry));
        sends.prune(now);
    }
}

impl Drop for Answering {
    fn drop(&mut self) {
        if let Some(tx) = self.tx.take() {
            self.end(false);
            drop(tx);
        }
    }
}

/// The `409` a key used for another target or message gets.
fn reused() -> ApiError {
    ApiError::hinted(
        StatusCode::CONFLICT,
        REUSED,
        "this idempotencyKey was already used for another message or target; mint a new one",
    )
}

#[cfg(test)]
mod tests;
