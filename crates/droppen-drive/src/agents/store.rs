//! Persistent session lineage (`agent-meta`) and audit logging (`agent_audit_log`)
//! for the local agent bus, stored in the instance SQLite database.

use std::collections::HashMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use droppen_base::text::sha256_hex;
use droppen_base::time::now_ms;
use droppen_instance::db::{AgentAuditEntry, Db, NewAgentAudit, AGENT_META};
use droppen_instance::paths::Paths;
use droppen_sessions::attention::seen::key_of;
use droppen_sessions::Source;

/// Lineage metadata recorded for a session spawned through `start_session`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSessionMeta {
    /// Canonical `<source>/<id>` ref of the calling session that spawned this one.
    pub created_by: String,
    /// Canonical `<source>/<id>` ref this session should report back to.
    pub report_to: String,
    /// ISO-8601 creation timestamp.
    pub created_at: String,
    /// Working directory the session was launched in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Claude CLI peer name (`@name`), when discovered at launch time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_name: Option<String>,
    /// The login the session was launched under; absent for an ACP agent,
    /// which runs on its own configuration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<AgentAccount>,
    /// Effective permission mode the session was launched with, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission: Option<String>,
    /// How `permission` was chosen (`explicit` or `default`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_source: Option<String>,
}

/// Which login a `start_session` launch runs under: the account's id and
/// display name, never anything of its credential.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentAccount {
    /// Stored account uuid; `null` is the CLI's own local login.
    pub id: Option<String>,
    /// The account's label, or [`LOCAL_ACCOUNT`] for the CLI's own login.
    pub name: String,
}

/// What `start_session` takes for, and its records call, the CLI's own login.
pub const LOCAL_ACCOUNT: &str = "local";

/// How the envelope and the audit log name the CLI's own login: in brackets,
/// so that a stored account somebody labelled `local` is never mistaken for it.
pub const LOCAL_LOGIN_MARKER: &str = "(local login)";

impl AgentAccount {
    /// The CLI's own login.
    pub fn local() -> Self {
        Self {
            id: None,
            name: LOCAL_ACCOUNT.to_string(),
        }
    }

    /// `name (id)` for a stored account, [`LOCAL_LOGIN_MARKER`] for the CLI's
    /// own login: how the audit log names it.
    pub fn describe(&self) -> String {
        match &self.id {
            Some(id) => format!("{} ({id})", self.name),
            None => LOCAL_LOGIN_MARKER.to_string(),
        }
    }
}

/// The per-instance SQLite database backing agent lineage and audit logs.
pub(crate) fn db(paths: &Paths) -> Arc<Db> {
    droppen_instance::db::at(paths.instance_db())
}

/// Persist lineage metadata for `(source, id)`.
pub fn save_meta(paths: &Paths, source: Source, id: &str, meta: &AgentSessionMeta) {
    let key = key_of(source, id);
    match serde_json::to_string(meta) {
        Ok(encoded) => db(paths).kv_set(AGENT_META, &key, &encoded),
        Err(error) => tracing::warn!(session = %key, %error, "agents: cannot encode session lineage metadata"),
    }
}

/// Read persisted lineage metadata for `(source, id)`.
pub fn get_meta(paths: &Paths, source: Source, id: &str) -> Option<AgentSessionMeta> {
    let encoded = db(paths).kv_get(AGENT_META, &key_of(source, id))?;
    serde_json::from_str(&encoded).ok()
}

/// Read all persisted agent lineage rows, keyed by `<source>/<id>`.
pub fn all_meta(paths: &Paths) -> HashMap<String, AgentSessionMeta> {
    db(paths)
        .kv_scope(AGENT_META)
        .into_iter()
        .filter_map(|(key, encoded)| serde_json::from_str(&encoded).ok().map(|meta| (key, meta)))
        .collect()
}

/// Record one agent-bus write action in `agent_audit_log` and emit a structured trace.
///
/// The summary stays in the table and out of the trace: some summaries quote
/// what an agent wrote (a question, a permission prompt's title), and the
/// server log is a file people paste into bug reports.
#[allow(clippy::too_many_arguments)]
pub fn record_audit(
    paths: &Paths,
    caller_ref: &str,
    action: &str,
    target_ref: Option<&str>,
    request_id: Option<&str>,
    summary: &str,
    reason: Option<&str>,
    content: &str,
) {
    let digest = sha256_hex(content.as_bytes());
    let created_ms = now_ms();
    db(paths).record_agent_audit(&NewAgentAudit {
        created_ms,
        caller_ref,
        action,
        target_ref,
        request_id,
        summary,
        reason,
        content_sha256: &digest,
    });
    tracing::info!(
        caller = %caller_ref,
        action = %action,
        target = target_ref.unwrap_or("-"),
        request_id = request_id.unwrap_or("-"),
        sha256 = %digest,
        "agents: audit"
    );
}

/// Read recent audit entries for inspection and verification.
pub fn list_audit(paths: &Paths, target_ref: Option<&str>, limit: usize) -> Vec<AgentAuditEntry> {
    db(paths).list_agent_audit(target_ref, limit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meta_and_audit_round_trip_through_instance_db() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(dir.path().to_path_buf());

        let meta = AgentSessionMeta {
            created_by: "claude/boss".to_string(),
            report_to: "claude/boss".to_string(),
            created_at: "2026-11-28T18:00:00.000Z".to_string(),
            cwd: Some("/repo".to_string()),
            agent_name: Some("worker-a".to_string()),
            account: Some(AgentAccount {
                id: Some("56a10c00-5833-481a-8964-6c1ae60d0f75".to_string()),
                name: "Gateway".to_string(),
            }),
            permission: Some("bypassPermissions".to_string()),
            permission_source: Some("explicit".to_string()),
        };
        save_meta(&paths, Source::Claude, "w1", &meta);
        assert_eq!(get_meta(&paths, Source::Claude, "w1"), Some(meta.clone()));
        assert_eq!(all_meta(&paths).get("claude/w1"), Some(&meta));

        record_audit(
            &paths,
            "claude/boss",
            "start_session",
            Some("claude/w1"),
            None,
            "started claude session",
            None,
            "hello worker",
        );
        let entries = list_audit(&paths, Some("claude/w1"), 10);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].caller_ref, "claude/boss");
        assert_eq!(entries[0].action, "start_session");
        assert_eq!(entries[0].content_sha256, sha256_hex(b"hello worker"));
    }

    /// Every field of every event, as `name=value` text.
    struct Fields(std::sync::Arc<std::sync::Mutex<String>>);

    impl tracing::Subscriber for Fields {
        fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            struct Visit<'a>(&'a mut String);
            impl tracing::field::Visit for Visit<'_> {
                fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                    self.0.push_str(&format!("{}={value:?} ", field.name()));
                }
            }
            let mut out = self.0.lock().unwrap();
            event.record(&mut Visit(&mut out));
            out.push('\n');
        }
        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
    }

    /// An audit summary can quote an agent (the question it asked), so it
    /// goes to the table and not to the server log, which keeps what the
    /// table row can be found by.
    #[test]
    fn an_audit_summary_stays_out_of_the_log() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = Paths::new(dir.path().to_path_buf());
        let logged = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        // A second dispatcher, so a call site another test thread reached
        // first still asks this thread's subscriber instead of caching "never".
        let _second = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
        let _guard = tracing::subscriber::set_default(Fields(logged.clone()));
        tracing::callsite::rebuild_interest_cache();

        record_audit(
            &paths,
            "claude/boss",
            "answer_question",
            Some("claude/w1"),
            Some("q-1"),
            "answered question 'a synthetic question about the deploy'",
            Some("a synthetic reason"),
            "a synthetic answer",
        );

        let text = logged.lock().unwrap().clone();
        assert!(!text.contains("synthetic"), "{text}");
        assert!(text.contains("agents: audit"), "{text}");
        assert!(text.contains("action=answer_question") && text.contains("request_id=\"q-1\""), "{text}");
        assert!(text.contains(&format!("sha256={}", sha256_hex(b"a synthetic answer"))), "{text}");
        let entries = list_audit(&paths, Some("claude/w1"), 10);
        assert_eq!(
            entries[0].summary, "answered question 'a synthetic question about the deploy'",
            "the table still has it"
        );
    }
}
