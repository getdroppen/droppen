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
//! In memory: a key is its caller's own, and the send made again under it
//! comes while the server that made the first runs. A person's message ids
//! are kept with the session's receipts, which its feed carries and which
//! outlive the server; these are neither.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::future::{BoxFuture, FutureExt, Shared};
use gotcha::axum::http::StatusCode;
use tokio::sync::oneshot;

use droppen_http::error::ApiError;

use super::types::SendAgentMessageResponse;

/// What a send answers.
type Answer = Result<SendAgentMessageResponse, ApiError>;

/// How long a send's answer is kept for one made again: longer than a send
/// takes at worst ([`droppen_provider::AGENT_OPEN_BUDGET`]) and its caller
/// waits for it, so a send made again once the caller gave up finds it.
const KEEP_FOR: Duration = Duration::from_secs(60 * 60);

/// The `error` a key used for another send gets.
pub(crate) const REUSED: &str = "idempotency_key_reused";

/// The sends made under a key, by caller and key.
#[derive(Default)]
pub(crate) struct KeyedSends(Arc<Mutex<Sends>>);

#[derive(Default)]
struct Sends {
    by_key: HashMap<String, Keyed>,
    /// How many were made, which numbers the next.
    made: u64,
}

/// One send under a key.
struct Keyed {
    /// Which send this is, so that only its own end forgets it.
    entry: u64,
    /// What was sent where: a key is for one send.
    what: String,
    /// When it was made.
    at: Instant,
    /// Its answer, once it is in.
    answer: Shared<BoxFuture<'static, Answer>>,
}

impl KeyedSends {
    /// Make the send `deliver` makes, of `what`, under `key`, on a task of its
    /// own; or, when one was made under `key` already, answer as it does.
    pub(crate) async fn send<F>(&self, key: String, what: String, deliver: F) -> Answer
    where
        F: Future<Output = Answer> + Send + 'static,
    {
        let (answer, first) = {
            let mut sends = self.0.lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            sends.by_key.retain(|_, send| now.duration_since(send.at) < KEEP_FOR);
            match sends.by_key.get(&key) {
                Some(send) if send.what != what => return Err(reused()),
                Some(send) => (send.answer.clone(), None),
                None => {
                    sends.made += 1;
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
                            at: now,
                            answer: answer.clone(),
                        },
                    );
                    (answer, Some((entry, tx)))
                }
            }
        };
        let again = first.is_none();
        if let Some((entry, tx)) = first {
            self.start(key, entry, deliver, tx);
        }
        let mut answer = answer.await?;
        if again {
            answer.duplicate = Some(true);
        }
        Ok(answer)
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
}

/// Hands a send's answer to those waiting for it. A refusal is forgotten
/// before it is handed over, so the send made again under its key once this
/// one is refused is a fresh one; and so is a send that never answers, as
/// it panicked.
struct Answering {
    sends: Arc<Mutex<Sends>>,
    key: String,
    entry: u64,
    tx: Option<oneshot::Sender<Answer>>,
}

impl Answering {
    fn answer(mut self, answer: Answer) {
        if answer.is_err() {
            self.forget();
        }
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(answer);
        }
    }

    /// Forget the send, unless another took its key since.
    fn forget(&self) {
        let mut sends = self.sends.lock().unwrap_or_else(|e| e.into_inner());
        if sends.by_key.get(&self.key).is_some_and(|send| send.entry == self.entry) {
            sends.by_key.remove(&self.key);
        }
    }
}

impl Drop for Answering {
    fn drop(&mut self) {
        if let Some(tx) = self.tx.take() {
            self.forget();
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
mod tests {
    use super::*;

    /// A send's answer outlives the longest a send takes and its caller waits.
    #[test]
    fn an_answer_is_kept_past_the_longest_send() {
        assert!(KEEP_FOR > 2 * droppen_provider::AGENT_OPEN_BUDGET, "{KEEP_FOR:?}");
    }
}
