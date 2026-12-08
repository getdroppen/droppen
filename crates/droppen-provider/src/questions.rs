//! `AskUserQuestion`, answered from wherever the user happens to be.
//!
//! # What the CLI does
//!
//! claude only offers the tool to a `-p` process that has somewhere to send a
//! permission prompt. Started with `--permission-prompt-tool stdio`, it writes
//! the call to stdout as a control request and blocks the turn on it — with no
//! timeout at all — until a control response naming the same `request_id`
//! comes back on stdin:
//!
//! ```text
//! {"type":"control_request","request_id":"…","request":{"subtype":"can_use_tool",
//!  "tool_name":"AskUserQuestion","input":{"questions":[…]},"tool_use_id":"toolu_…"}}
//! {"type":"control_response","response":{"subtype":"success","request_id":"…",
//!  "response":{"behavior":"allow","updatedInput":{"questions":[…],"answers":{"<question>":"Blue"}}}}}
//! ```
//!
//! None of this is documented. It was read off claude 2.1.295 driven against a
//! mock API, and every shape it depends on is spelled in this file and nowhere
//! else: [`PermissionRequest::parse`] reads the request, [`allow`] and [`deny`]
//! write the answer, [`control_response`] wraps it. The parts that were found
//! the hard way:
//!
//! * `updatedInput.questions` must be the tool input's array **verbatim** — the
//!   CLI rebuilds the tool call from it, and a missing one fails the call;
//! * `answers` is keyed by the exact question text, and a multi-select answer
//!   is *one* string, the labels joined with `", "` ([`join_choices`]);
//! * a `response` replaces the answers in what the model is told, rather than
//!   joining them — see [`allow`] for what is sent instead;
//! * the CLI validates none of it: an unknown key is dropped, a duplicate or
//!   unknown `request_id` is ignored. The second fact is what makes re-sending
//!   a stored answer after a restart safe ([`Stored::delivery`]).
//!
//! # Everything else that now asks
//!
//! The flag routes *every* prompt the CLI would have shown a terminal user down
//! the same channel — a write outside the workspace, `.git/config`, the plan
//! tools, an ask rule. Under `--permission-mode auto` those were refused without
//! a word, and they still are: the driver answers each one with [`deny`] the
//! moment it arrives, worded by [`permission_denial`]. Nothing here ever grants
//! a permission; the one thing the user is asked is the question the agent
//! asked.
//!
//! # The record
//!
//! One row per question in the instance's `state.db` (`session_questions`),
//! keyed by the CLI's `request_id`. An answer is a compare-and-set out of
//! `pending`, made **before** anything is written to the CLI, so a second
//! device answering the same question finds the row already moved and is told
//! who answered it and when, rather than sending a second answer into a turn
//! that has moved on.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use droppen_instance::db::Db;
use droppen_http::openapi_ext::Nullable;
use droppen_sessions::delivery::{QuestionState, SessionQuestion};
use droppen_sessions::util::QuestionEntry;

/// How long a question is remembered once it is no longer waiting.
pub const KEEP_FOR_MS: i64 = 7 * 24 * 60 * 60 * 1000;
/// The most questions a session's state carries.
pub const RECENT_CAP: usize = 20;
/// How often the prune runs, at most.
const PRUNE_EVERY_MS: i64 = 10 * 60 * 1000;

/// What a dismissed question tells the agent.
pub const DISMISSED: &str = "The user chose not to answer this question. Use your own judgement and carry on.";

/// What an agent is told when a question it asked was answered by a message
/// sent after its process had already gone, and the process turns out to be
/// still waiting on it after all — see [`crate`]'s replay.
pub const ANSWERED_ELSEWHERE: &str = "The user answered this question in a separate message; read it and carry on.";

/// What the user chose, as it is kept and as it is written to the CLI.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answer {
    /// Question text → the answer, already joined.
    #[serde(default)]
    pub answers: BTreeMap<String, String>,
    /// Question text → a note the user added beside their choice.
    #[serde(default)]
    pub notes: BTreeMap<String, String>,
    /// Free text: the user's own words, with or without a choice.
    #[serde(default)]
    pub response: Option<String>,
}

/// One row of `session_questions`.
#[derive(Debug, Clone, PartialEq)]
pub struct Stored {
    /// The CLI's id for the request.
    pub request_id: String,
    /// The session that asked.
    pub session_id: String,
    /// The `tool_use` the question is.
    pub tool_use_id: Option<String>,
    /// The tool input's `questions` array, verbatim: [`allow`] echoes it.
    pub questions: Value,
    /// Where it is in its life.
    pub state: QuestionState,
    /// What the user chose, once they did.
    pub answer: Option<Answer>,
    /// The permission response written to the CLI for this question, kept so
    /// that a server which died between the compare-and-set and the write can
    /// write it again — the CLI ignores a response it has already had.
    pub delivery: Option<Value>,
    /// Who answered or dismissed it.
    pub answered_by: Option<String>,
    /// When, epoch milliseconds.
    pub answered_ms: Option<i64>,
    /// When claude asked it, epoch milliseconds.
    pub created_ms: i64,
}

impl Stored {
    /// The row in the shape the API speaks.
    pub fn wire(&self) -> SessionQuestion {
        SessionQuestion {
            request_id: self.request_id.clone(),
            tool_use_id: Nullable(self.tool_use_id.clone()),
            questions: entries(&self.questions),
            state: self.state,
            answers: Nullable(
                self.answer
                    .as_ref()
                    .filter(|answer| !answer.answers.is_empty())
                    .map(|answer| answer.answers.clone()),
            ),
            response: Nullable(self.answer.as_ref().and_then(|answer| answer.response.clone())),
            answered_by: Nullable(self.answered_by.clone()),
            answered_at: Nullable(self.answered_ms.map(droppen_accounts::rest::iso_ms)),
            created_at: droppen_accounts::rest::iso_ms(self.created_ms),
        }
    }
}

/// A questions array, in the transcript's own structured form.
fn entries(questions: &Value) -> Vec<QuestionEntry> {
    let mut input = Map::new();
    input.insert("questions".to_string(), questions.clone());
    droppen_sessions::tool_display::extract_questions(&input).unwrap_or_default()
}

/// The question store, over the instance database.
#[derive(Debug)]
pub struct Questions {
    db: Arc<Db>,
    /// When the last prune ran.
    prune_gate: droppen_instance::db::PruneGate,
}

const COLUMNS: &str = "request_id, session_id, tool_use_id, questions, state, answer, delivery, answered_by, answered_ms, created_ms";

fn stored_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Stored> {
    let json = |text: Option<String>| text.and_then(|text| serde_json::from_str::<Value>(&text).ok());
    Ok(Stored {
        request_id: row.get(0)?,
        session_id: row.get(1)?,
        tool_use_id: row.get(2)?,
        questions: json(Some(row.get(3)?)).unwrap_or(Value::Array(Vec::new())),
        state: QuestionState::from_stored(&row.get::<_, String>(4)?),
        answer: json(row.get(5)?).and_then(|value| serde_json::from_value(value).ok()),
        delivery: json(row.get(6)?),
        answered_by: row.get(7)?,
        answered_ms: row.get(8)?,
        created_ms: row.get(9)?,
    })
}

impl Questions {
    /// The store over an open instance database.
    pub fn new(db: Arc<Db>) -> Self {
        Self {
            db,
            prune_gate: droppen_instance::db::PruneGate::new(PRUNE_EVERY_MS),
        }
    }

    /// Write down a question claude has just asked. `true` when it is new —
    /// the one time it is worth telling a phone about — and `false` for one
    /// already on file, which is what a replay after a restart finds.
    pub fn open(&self, request_id: &str, session: &str, tool_use_id: Option<&str>, questions: &Value, now: i64) -> bool {
        self.prune_now_and_then(now);
        let inserted = self.db.write(|tx| {
            tx.execute(
                "INSERT OR IGNORE INTO session_questions
                     (request_id, session_id, tool_use_id, questions, state, created_ms, updated_ms)
                 VALUES (?1, ?2, ?3, ?4, 'pending', ?5, ?5)",
                rusqlite::params![request_id, session, tool_use_id, questions.to_string(), now],
            )
        });
        match inserted {
            Ok(changed) => changed > 0,
            Err(error) => {
                tracing::warn!(path = %self.db.path().display(), request_id, %error, "cannot record a question");
                false
            }
        }
    }

    /// One question, by the CLI's id for it.
    pub fn get(&self, request_id: &str) -> Option<Stored> {
        self.db
            .read(|conn| {
                conn.query_row(
                    &format!("SELECT {COLUMNS} FROM session_questions WHERE request_id = ?1"),
                    [request_id],
                    stored_row,
                )
                .optional()
            })
            .ok()
            .flatten()
    }

    /// Move a question out of one of `from` into `to`, and only if nobody has
    /// moved it first.
    ///
    /// The whole of "a second device is told it was already answered": one
    /// `UPDATE … WHERE state IN (…)` on the one connection, so of two answers
    /// racing for one question exactly one changes a row. `Ok` carries the row
    /// as it now stands; `Err` carries it as somebody else left it — boxed, it
    /// is the rare arm — or `None` when there is no such question at all.
    #[allow(clippy::too_many_arguments)]
    pub fn resolve(
        &self,
        request_id: &str,
        from: &[QuestionState],
        to: QuestionState,
        answer: Option<&Answer>,
        delivery: Option<&Value>,
        by: Option<&str>,
        now: i64,
    ) -> Result<Stored, Option<Box<Stored>>> {
        // The states are this module's own words, never a caller's, so they are
        // spelled into the statement rather than bound: SQLite has no way to
        // bind a list.
        let from = from.iter().map(|state| format!("'{}'", state.as_str())).collect::<Vec<_>>().join(", ");
        // A person's decision is stamped with who and when; a question that
        // merely ran out (cancelled, expired) keeps whatever it had.
        let decided = matches!(to, QuestionState::Answered | QuestionState::Dismissed);
        let sql = format!(
            "UPDATE session_questions
                SET state = ?2,
                    answer = COALESCE(?3, answer),
                    delivery = COALESCE(?4, delivery),
                    answered_by = CASE WHEN ?6 THEN ?5 ELSE answered_by END,
                    answered_ms = CASE WHEN ?6 THEN ?7 ELSE answered_ms END,
                    updated_ms = ?7
              WHERE request_id = ?1 AND state IN ({from})"
        );
        let answer = answer.and_then(|answer| serde_json::to_string(answer).ok());
        let delivery = delivery.map(Value::to_string);
        let changed = self
            .db
            .write(|tx| tx.execute(&sql, rusqlite::params![request_id, to.as_str(), answer, delivery, by, decided, now]));
        match changed {
            Ok(1) => self.get(request_id).ok_or(None),
            Ok(_) => Err(self.get(request_id).map(Box::new)),
            Err(error) => {
                tracing::warn!(path = %self.db.path().display(), request_id, %error, "cannot record what became of a question");
                Err(self.get(request_id).map(Box::new))
            }
        }
    }

    /// Close a question nobody answered: the turn was stopped, claude withdrew
    /// it, or the process went. `true` when it was still pending.
    pub fn close(&self, request_id: &str, to: QuestionState, now: i64) -> bool {
        self.resolve(request_id, &[QuestionState::Pending], to, None, None, None, now).is_ok()
    }

    /// Take a question back from `from` to `to`, forgetting any answer: an
    /// answer that could not be delivered, or an expired question a re-attached
    /// process turns out to be waiting on after all. `true` when it moved.
    pub fn rewind(&self, request_id: &str, from: QuestionState, to: QuestionState, now: i64) -> bool {
        let rewound = self.db.write(|tx| {
            tx.execute(
                "UPDATE session_questions
                    SET state = ?3, answer = NULL, delivery = NULL, answered_by = NULL, answered_ms = NULL, updated_ms = ?4
                  WHERE request_id = ?1 AND state = ?2",
                rusqlite::params![request_id, from.as_str(), to.as_str(), now],
            )
        });
        matches!(rewound, Ok(1))
    }

    /// The questions still pending for one session, oldest first.
    pub fn pending_for(&self, session: &str) -> Vec<Stored> {
        self.db
            .read(|conn| {
                let mut stmt = conn.prepare_cached(&format!(
                    "SELECT {COLUMNS} FROM session_questions
                      WHERE session_id = ?1 AND state = 'pending' ORDER BY created_ms, request_id"
                ))?;
                let rows = stmt.query_map([session], stored_row)?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            })
            .unwrap_or_default()
    }

    /// All currently pending questions across all sessions, oldest first.
    pub fn all_pending(&self) -> Vec<Stored> {
        self.db
            .read(|conn| {
                let mut stmt = conn.prepare_cached(&format!(
                    "SELECT {COLUMNS} FROM session_questions
                      WHERE state = 'pending' ORDER BY created_ms ASC, request_id ASC"
                ))?;
                let rows = stmt.query_map([], stored_row)?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            })
            .unwrap_or_default()
    }

    /// Expire every pending question whose session has no process behind it in
    /// `held`. Run once a boot has re-attached to what survived it: a question
    /// whose process did not survive can no longer be answered in its turn.
    pub fn expire_unheld(&self, held: &HashSet<String>, now: i64) -> usize {
        let pending: Vec<(String, String)> = self
            .db
            .read(|conn| {
                let mut stmt = conn.prepare("SELECT request_id, session_id FROM session_questions WHERE state = 'pending'")?;
                let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            })
            .unwrap_or_default();
        pending
            .into_iter()
            .filter(|(_, session)| !held.contains(session))
            .filter(|(request_id, _)| self.close(request_id, QuestionState::Expired, now))
            .count()
    }

    /// The questions a session's state carries: the newest [`RECENT_CAP`] of
    /// the last [`KEEP_FOR_MS`], oldest first.
    pub fn for_session(&self, session: &str, now: i64) -> Vec<SessionQuestion> {
        let read = self.db.read(|conn| {
            let mut stmt = conn.prepare_cached(&format!(
                "SELECT {COLUMNS} FROM session_questions
                  WHERE session_id = ?1 AND (state = 'pending' OR created_ms >= ?2)
                  ORDER BY created_ms DESC, request_id DESC
                  LIMIT ?3"
            ))?;
            let rows = stmt.query_map(rusqlite::params![session, now - KEEP_FOR_MS, RECENT_CAP as i64], stored_row)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
        });
        match read {
            Ok(rows) => rows.iter().rev().map(Stored::wire).collect(),
            Err(error) => {
                tracing::warn!(path = %self.db.path().display(), %error, "cannot read a session's questions");
                Vec::new()
            }
        }
    }

    /// Forget every settled question older than [`KEEP_FOR_MS`]. A pending one
    /// is kept however old it is: something is still waiting on it.
    pub fn prune(&self, now: i64) {
        self.db.commit("the question prune", |tx| {
            tx.execute(
                "DELETE FROM session_questions WHERE created_ms < ?1 AND state != 'pending'",
                [now - KEEP_FOR_MS],
            )?;
            Ok(())
        });
    }

    fn prune_now_and_then(&self, now: i64) {
        if self.prune_gate.due(now) {
            self.prune(now);
        }
    }
}

// ------------------------------------------------------------ the protocol

/// A `can_use_tool` control request: claude asking whether it may run a tool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionRequest {
    /// What the response has to name.
    pub request_id: String,
    /// The tool it wants. `AskUserQuestion` is a question; everything else is
    /// a permission prompt, and refused.
    pub tool_name: String,
    /// The `tool_use` the request is about.
    pub tool_use_id: Option<String>,
    /// The tool's input, as the model wrote it.
    pub input: Value,
    /// Why the CLI is asking, in its own words, when it says.
    pub reason: Option<String>,
    /// Rules Claude suggests applying if the user chooses "Always allow".
    pub permission_suggestions: Option<Value>,
}

/// The tool that is a question rather than a permission.
pub const QUESTION_TOOL: &str = "AskUserQuestion";

impl PermissionRequest {
    /// Read one stdout line already parsed as a `control_request`; `None` for
    /// any other request, or one too malformed to answer.
    pub fn parse(line: &Value) -> Option<PermissionRequest> {
        let request = line.get("request")?;
        if request.get("subtype").and_then(Value::as_str) != Some("can_use_tool") {
            return None;
        }
        let text = |value: &Value| -> Option<String> {
            match value {
                Value::String(text) if !text.trim().is_empty() => Some(text.clone()),
                // Tolerated in the shape the SDK types describe it: an object
                // naming the rule or mode that decided.
                Value::Object(object) => ["reason", "type"]
                    .iter()
                    .find_map(|key| object.get(*key).and_then(Value::as_str))
                    .map(str::to_owned),
                _ => None,
            }
        };
        Some(PermissionRequest {
            request_id: line.get("request_id").and_then(Value::as_str)?.to_string(),
            tool_name: request.get("tool_name").and_then(Value::as_str).unwrap_or_default().to_string(),
            tool_use_id: request.get("tool_use_id").and_then(Value::as_str).map(str::to_owned),
            input: request.get("input").cloned().unwrap_or(Value::Null),
            reason: ["decision_reason", "blocked_path"]
                .iter()
                .find_map(|key| request.get(*key).and_then(text)),
            permission_suggestions: request
                .get("permission_suggestions")
                .filter(|value| value.as_array().is_some_and(|items| !items.is_empty()))
                .cloned(),
        })
    }

    /// Whether this is the agent asking the user something.
    pub fn is_question(&self) -> bool {
        self.tool_name == QUESTION_TOOL
    }

    /// The questions array the answer has to echo, verbatim.
    pub fn questions(&self) -> Value {
        self.input.get("questions").cloned().unwrap_or(Value::Array(Vec::new()))
    }
}

/// The permission response that answers a question.
///
/// What claude 2.1.295 makes of it, read back off the tool result it hands the
/// model: `answers` and `annotations` become `The user answered: "<question>"=
/// "<answer>" notes: <note>, …`, while a `response` becomes `The user
/// responded: <text>` — **instead of** the answers, which are then dropped
/// without a word. So `response` is only ever sent on its own, for words the
/// user typed in place of a choice (a message typed into the composer while the
/// question is open). Typed *beside* a choice, the same words ride as a note on
/// the last question answered, where the model reads them with the choice.
pub fn allow(questions: &Value, answer: &Answer) -> Value {
    let response = answer.response.as_deref().map(str::trim).filter(|response| !response.is_empty());
    let mut notes = answer.notes.clone();
    if let (Some(response), Some(last)) = (response, last_answered(questions, answer)) {
        let note = notes.entry(last).or_default();
        *note = if note.trim().is_empty() {
            response.to_string()
        } else {
            format!("{}; {response}", note.trim())
        };
    }
    let updated_input = AnsweredInput {
        questions,
        answers: &answer.answers,
        annotations: notes.iter().map(|(question, notes)| (question.as_str(), Note { notes })).collect(),
        response: response.filter(|_| answer.answers.is_empty()),
    };
    PermissionResult::Allow { updated_input }.to_value()
}

/// A permission response, as claude reads it: tagged `behavior`.
#[derive(Serialize)]
#[serde(tag = "behavior", rename_all = "lowercase")]
enum PermissionResult<'a> {
    /// Go ahead, with the tool's input as the user filled it in.
    Allow {
        #[serde(rename = "updatedInput")]
        updated_input: AnsweredInput<'a>,
    },
    /// Do not, and tell the agent why.
    Deny { message: &'a str },
}

impl PermissionResult<'_> {
    /// As the answer is stored and written: a [`Value`], which a row written by
    /// another version is too.
    fn to_value(&self) -> Value {
        // Strings, the CLI's own questions and maps of strings. A field that
        // could fail must fail loudly: a `null` answer would leave claude
        // blocked on its question with nothing said.
        serde_json::to_value(self).expect("permission answers encode")
    }
}

/// `AskUserQuestion`'s input with the user's answer in it: the questions as the
/// CLI asked them, then the answers, the notes and a typed response, each
/// left out when there is none.
#[derive(Serialize)]
struct AnsweredInput<'a> {
    questions: &'a Value,
    answers: &'a BTreeMap<String, String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    annotations: BTreeMap<&'a str, Note<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    response: Option<&'a str>,
}

/// The note beside one answer.
#[derive(Serialize)]
struct Note<'a> {
    notes: &'a str,
}

/// The last question, in the order they were asked, that has an answer.
fn last_answered(questions: &Value, answer: &Answer) -> Option<String> {
    question_texts(questions)
        .into_iter()
        .rev()
        .find(|question| answer.answers.contains_key(question))
        .or_else(|| answer.answers.keys().next_back().cloned())
}

/// The permission response that refuses, with what the agent is told.
pub fn deny(message: &str) -> Value {
    PermissionResult::Deny { message }.to_value()
}

/// One line of stdin answering `request_id`.
pub fn control_response(request_id: &str, response: &Value) -> String {
    ControlResponse {
        response: ControlResult::Success { request_id, response },
    }
    .line()
}

/// One line of stdin refusing a control request this server does not handle,
/// so the CLI is not left waiting on an answer that will never come.
pub fn control_error(request_id: &str, error: &str) -> String {
    ControlResponse {
        response: ControlResult::Error { request_id, error },
    }
    .line()
}

/// A `control_response` line: claude's own request answered or refused.
#[derive(Serialize)]
#[serde(tag = "type", rename = "control_response")]
struct ControlResponse<'a> {
    response: ControlResult<'a>,
}

/// What a `control_response` says, tagged `subtype`.
#[derive(Serialize)]
#[serde(tag = "subtype", rename_all = "lowercase")]
enum ControlResult<'a> {
    Success { request_id: &'a str, response: &'a Value },
    Error { request_id: &'a str, error: &'a str },
}

impl ControlResponse<'_> {
    /// The line, without its newline.
    fn line(&self) -> String {
        // Strings and an answer that was a `Value` already. An empty line
        // would leave claude waiting on its request.
        serde_json::to_string(self).expect("control responses encode")
    }
}

/// What a refused permission prompt tells the agent.
///
/// Worded so that the model reads it as a refusal it should route around — as
/// it read the CLI's own refusal before the prompt tool was switched on — and
/// so that a person reading the transcript can tell who refused it.
pub fn permission_denial(request: &PermissionRequest) -> String {
    let tool = if request.tool_name.is_empty() {
        "this tool"
    } else {
        request.tool_name.as_str()
    };
    match request.reason.as_deref() {
        Some(reason) => format!(
            "Permission to use {tool} was denied ({reason}). This session runs under Droppen, \
             which does not grant interactive permissions; do it another way or ask the user to."
        ),
        None => format!(
            "Permission to use {tool} was denied. This session runs under Droppen, which does \
             not grant interactive permissions; do it another way or ask the user to."
        ),
    }
}

/// A multi-select answer, as the CLI takes it: one string.
pub fn join_choices(values: &[String]) -> String {
    values
        .iter()
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
        .collect::<Vec<_>>()
        .join(", ")
}

/// The question texts a questions array asks, in order.
pub fn question_texts(questions: &Value) -> Vec<String> {
    questions
        .as_array()
        .map(|questions| {
            questions
                .iter()
                .filter_map(|question| question.get("question").and_then(Value::as_str))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// One line saying what was asked, for a notification and a log: the first
/// question, and how many more came with it.
pub fn headline(questions: &Value) -> String {
    let asked = question_texts(questions);
    match asked.as_slice() {
        [] => "a question".to_string(),
        [one] => one.clone(),
        [first, rest @ ..] => format!("{first} (+{} more)", rest.len()),
    }
}

/// The most an answer may say, in characters, counted over its choices, its
/// notes and its free text together: the bound every prompt has
/// (`validate_text`), because every word of it reaches the CLI.
pub const MAX_ANSWER_CHARS: usize = 100_000;

/// Refuse an answer too long to hand the CLI.
pub fn check_answer_size(answer: &Answer) -> Result<(), String> {
    let said: usize = answer
        .answers
        .values()
        .chain(answer.notes.values())
        .chain(answer.response.iter())
        .map(|text| text.chars().count())
        .sum();
    if said > MAX_ANSWER_CHARS {
        return Err(format!("an answer is at most {MAX_ANSWER_CHARS} characters"));
    }
    Ok(())
}

/// Refuse an answer the question could not have been given: a key that is not
/// one of its questions, or nothing at all.
pub fn check_answer(questions: &Value, answer: &Answer) -> Result<(), String> {
    let asked = question_texts(questions);
    for key in answer.answers.keys().chain(answer.notes.keys()) {
        if !asked.iter().any(|question| question == key) {
            return Err(format!("not one of the questions asked: {key}"));
        }
    }
    let answered = answer.answers.values().any(|value| !value.trim().is_empty());
    let said = answer.response.as_deref().is_some_and(|response| !response.trim().is_empty());
    if !answered && !said {
        return Err("an answer needs a choice or some text".to_string());
    }
    Ok(())
}

/// An answer to a question whose process is gone, as an ordinary message.
///
/// The turn that asked is over — `--resume` closes the call with an
/// interruption and never asks again — so the answer can only arrive as the
/// user's next message, and it has to say what it is answering.
pub fn as_message(questions: &Value, answer: &Answer) -> String {
    let asked = question_texts(questions);
    let lines: Vec<String> = asked
        .iter()
        .filter_map(|question| {
            let value = answer.answers.get(question).filter(|value| !value.trim().is_empty())?;
            Some(match answer.notes.get(question).filter(|note| !note.trim().is_empty()) {
                Some(note) => format!("\"{question}\": {value} ({note})"),
                None => format!("\"{question}\": {value}"),
            })
        })
        .collect();
    let response = answer.response.as_deref().map(str::trim).filter(|response| !response.is_empty());
    let mut text = match (lines.as_slice(), response) {
        ([one], _) => format!("Answer to your question {one}"),
        ([], Some(response)) => {
            let question = asked.first().map(String::as_str).unwrap_or("your question");
            return format!("Answer to your question \"{question}\": {response}");
        }
        ([], None) => "Answer to your question.".to_string(),
        (many, _) => format!(
            "Answers to your questions:\n{}",
            many.iter().map(|line| format!("- {line}")).collect::<Vec<_>>().join("\n")
        ),
    };
    if let Some(response) = response {
        text.push_str("\n\n");
        text.push_str(response);
    }
    text
}

/// The `tool_use` ids a stream `user` line carries results for.
///
/// How a question is seen answered on stdout: the CLI echoes the tool result it
/// built from the response as an ordinary `user` event, so a replay that meets
/// one knows the question it answers is no longer open.
pub fn answered_tool_uses(line: &Value) -> Vec<String> {
    if line.get("type").and_then(Value::as_str) != Some("user") {
        return Vec::new();
    }
    line.pointer("/message/content")
        .and_then(Value::as_array)
        .map(|blocks| {
            blocks
                .iter()
                .filter(|block| block.get("type").and_then(Value::as_str) == Some("tool_result"))
                .filter_map(|block| block.get("tool_use_id").and_then(Value::as_str).map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// Epoch milliseconds, the clock every column here is kept in.
pub use droppen_base::time::now_ms;

#[cfg(test)]
mod tests;
