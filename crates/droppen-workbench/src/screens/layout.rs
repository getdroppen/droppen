//! A screen's pane tree, rebuilt from checked values: the sanitizers every stored and served layout goes through.

use serde::Serialize;
use serde_json::Value;

#[cfg(doc)]
use super::Screen;
use super::{new_id, MAX_CONTENT_ID, MAX_LEAF_ID, MAX_LEAVES, MIN_RATIO};

/// The content of a pane showing nothing yet.
#[cfg(test)]
pub(super) fn picker() -> Value {
    PaneContent::picker().to_value()
}

/// A leaf holding nothing — the shape an unusable node degrades to.
pub(super) fn picker_leaf() -> Value {
    Node::picker_leaf().to_value()
}

/// One node of a pane tree as the server stores and serves it (a [`Screen`]'s
/// `layout`), every field rebuilt from a value just checked.
#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Node {
    /// Two panes side by side (`row`) or stacked (`column`), `ratio` the first
    /// one's share.
    Split {
        id: String,
        direction: Direction,
        ratio: f64,
        children: Box<[Node; 2]>,
    },
    /// One pane.
    Leaf { id: String, content: PaneContent },
}

/// How a split lays out its two children.
#[derive(Debug, Serialize)]
#[serde(rename_all = "lowercase")]
enum Direction {
    Row,
    Column,
}

/// What a leaf shows, tagged `kind`. `machine` is there only on the kinds that
/// are on a device, and only when the client sent one ([`PaneContent::on`]).
#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case", rename_all_fields = "camelCase")]
pub(super) enum PaneContent {
    Picker {
        #[serde(skip_serializing_if = "Option::is_none")]
        machine: Option<String>,
    },
    Session {
        source: String,
        id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        machine: Option<String>,
    },
    Chat {
        chat_kind: String,
        id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        machine: Option<String>,
    },
    Terminal {
        id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        machine: Option<String>,
    },
    NewSession {
        #[serde(skip_serializing_if = "Option::is_none")]
        machine: Option<String>,
    },
    Tasks,
    /// `state` is the pane's own and opaque to the server: kept as sent, in the
    /// order sent, when [`ScreenContent::plugin_content`] lets it through.
    Plugin {
        plugin: String,
        pane: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        state: Option<serde_json::Map<String, Value>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        machine: Option<String>,
    },
    Files {
        #[serde(skip_serializing_if = "Option::is_none")]
        path: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        file: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        machine: Option<String>,
    },
    Browser {
        id: String,
    },
}

impl Node {
    /// A leaf holding nothing.
    fn picker_leaf() -> Self {
        Node::Leaf {
            id: new_id(),
            content: PaneContent::picker(),
        }
    }

    /// See [`ScreenNode::sanitize_node`].
    fn sanitize(raw: Option<&Value>, budget: &mut u32) -> Self {
        let Some(Value::Object(raw)) = raw else { return Self::picker_leaf() };

        let children = raw.get("children").and_then(Value::as_array).filter(|c| c.len() == 2);
        if let Some(children) = children {
            if raw.get("type").and_then(Value::as_str) == Some("split") && *budget >= 2 {
                *budget -= 1;
                let ratio = raw.get("ratio").and_then(Value::as_f64).unwrap_or(0.5).clamp(MIN_RATIO, 1.0 - MIN_RATIO);
                let direction = if raw.get("direction").and_then(Value::as_str) == Some("column") {
                    Direction::Column
                } else {
                    Direction::Row
                };
                return Node::Split {
                    id: raw.get("id").sanitize_id(),
                    direction,
                    ratio,
                    children: Box::new([Self::sanitize(children.first(), budget), Self::sanitize(children.get(1), budget)]),
                };
            }
        }
        Node::Leaf {
            id: raw.get("id").sanitize_id(),
            content: PaneContent::sanitize(raw.get("content")),
        }
    }

    /// As a [`Screen`]'s `layout` holds it.
    fn to_value(&self) -> Value {
        // Strings, clamped ratios and the plugin state, which always encode.
        serde_json::to_value(self).unwrap_or_default()
    }
}

impl PaneContent {
    /// The content of a pane showing nothing yet.
    fn picker() -> Self {
        PaneContent::Picker { machine: None }
    }

    /// The `kind` it is written under.
    fn kind(&self) -> &'static str {
        match self {
            PaneContent::Picker { .. } => "picker",
            PaneContent::Session { .. } => "session",
            PaneContent::Chat { .. } => "chat",
            PaneContent::Terminal { .. } => "terminal",
            PaneContent::NewSession { .. } => "new-session",
            PaneContent::Tasks => "tasks",
            PaneContent::Plugin { .. } => "plugin",
            PaneContent::Files { .. } => "files",
            PaneContent::Browser { .. } => "browser",
        }
    }

    /// On `machine`, for the kinds that are on a device — a session, a chat, a
    /// terminal, a folder, and a picker choosing from one; the others as they are.
    fn on(mut self, machine: &str) -> Self {
        match &mut self {
            PaneContent::Picker { machine: on }
            | PaneContent::Session { machine: on, .. }
            | PaneContent::Chat { machine: on, .. }
            | PaneContent::Terminal { machine: on, .. }
            | PaneContent::NewSession { machine: on }
            | PaneContent::Plugin { machine: on, .. }
            | PaneContent::Files { machine: on, .. } => *on = Some(machine.to_owned()),
            PaneContent::Tasks | PaneContent::Browser { .. } => {}
        }
        self
    }

    /// What a leaf shows: [`PaneContent::sanitize_kind`], with the device it is
    /// on ([`ScreenContent::content_machine`]) kept on the kinds that are on
    /// one — a session, a chat, a terminal, a folder, and a picker choosing
    /// from one.
    pub(super) fn sanitize(raw: Option<&Value>) -> Self {
        let content = Self::sanitize_kind(raw);
        if let Some(Value::Object(raw)) = raw {
            // Only on the kind that was sent: content that degraded (to a picker) is nobody's.
            if raw.get("kind").and_then(Value::as_str) == Some(content.kind()) {
                if let Some(machine) = raw.content_machine() {
                    return content.on(machine);
                }
            }
        }
        content
    }

    /// What a leaf shows, without the device it is on.
    ///
    /// Anything the server does not recognise — a newer client's pane kind, a
    /// corrupt file, a leaf whose id went missing — degrades to an empty slot
    /// the user can refill, which is always safe because the referenced
    /// resource is never touched either way.
    fn sanitize_kind(raw: Option<&Value>) -> Self {
        let Some(Value::Object(raw)) = raw else { return Self::picker() };
        let id = raw.content_id().map(str::to_owned);
        match raw.get("kind").and_then(Value::as_str) {
            Some("session") => match (id, raw.get("source").and_then(Value::as_str)) {
                (Some(id), Some(source @ ("claude" | "codex"))) => PaneContent::Session {
                    source: source.to_owned(),
                    id,
                    machine: None,
                },
                _ => Self::picker(),
            },
            Some("chat") => match (id, raw.get("chatKind").and_then(Value::as_str)) {
                (Some(id), Some(kind @ ("claude" | "codex" | "api"))) => PaneContent::Chat {
                    chat_kind: kind.to_owned(),
                    id,
                    machine: None,
                },
                _ => Self::picker(),
            },
            Some("terminal") => id.map_or_else(Self::picker, |id| PaneContent::Terminal { id, machine: None }),
            // The empty session view a session is started from: nothing of its own
            // to check, and it names no resource — it becomes a `session` pane
            // once its first message has started one.
            Some("new-session") => PaneContent::NewSession { machine: None },
            // The built-in task checklist. Kept for ever: a layout saved by an
            // older build still holds it, and the web reads it as the `tasks`
            // plugin's `checklist` pane.
            Some("tasks") => PaneContent::Tasks,
            // A plugin's pane. Kept whether or not that plugin is on — or even
            // bundled — for the reason `browser` below is: the server does not own
            // these ids, and degrading one would rewrite the user's layout on the
            // next save, so turning a plugin back on would not bring its pane back.
            Some("plugin") => raw.plugin_content().unwrap_or_else(Self::picker),
            Some("files") => {
                // Locations only; file API containment and authorization still
                // apply when the pane actually requests a directory or file.
                let location = |key: &str| {
                    raw.get(key)
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty() && s.len() <= 4096 && !s.contains('\0'))
                        .map(str::to_owned)
                };
                PaneContent::Files {
                    path: location("path"),
                    file: location("file"),
                    machine: None,
                }
            }
            // No route serves a browser pane, but a row written by an older build
            // still holds one and the web still renders it as a picker. Degrading it
            // here would silently rewrite the user's layout on the next save; the
            // server does not own these ids and must not.
            Some("browser") => id.map_or_else(Self::picker, |id| PaneContent::Browser { id }),
            _ => Self::picker(),
        }
    }

    /// As a leaf's `content` holds it.
    #[cfg(test)]
    pub(super) fn to_value(&self) -> Value {
        // Checked strings and the plugin state, which always encode.
        serde_json::to_value(self).unwrap_or_default()
    }
}

/// Rebuilding one node of a pane tree from checked values.
pub trait ScreenNode {
    /// An id the client supplied, or a fresh one.
    ///
    /// A blank id is as unusable as a missing one: it names nothing.
    fn sanitize_id(&self) -> String;

    /// A whole pane tree, rebuilt within one leaf budget.
    fn sanitize_layout(&self) -> Value;

    /// One node of the pane tree, rebuilt from checked values.
    ///
    /// `budget` is what bounds the recursion: a split costs one slot and yields
    /// two children, so a tree with [`MAX_LEAVES`] slots can nest at most that
    /// many splits no matter how deep the client's own tree goes. Once the
    /// budget is spent the node collapses to a leaf and the remaining subtree
    /// is dropped.
    fn sanitize_node(&self, budget: &mut u32) -> Value;
}

impl ScreenNode for Option<&Value> {
    fn sanitize_id(&self) -> String {
        self.and_then(Value::as_str)
            .filter(|id| !id.is_empty() && id.chars().count() <= MAX_LEAF_ID)
            .map(str::to_owned)
            .unwrap_or_else(new_id)
    }

    fn sanitize_layout(&self) -> Value {
        let mut budget = MAX_LEAVES;
        self.sanitize_node(&mut budget)
    }

    fn sanitize_node(&self, budget: &mut u32) -> Value {
        Node::sanitize(*self, budget).to_value()
    }
}

/// Reading one pane's content object.
trait ScreenContent {
    /// The resource id a pane's content references, if it is usable.
    fn content_id(&self) -> Option<&str>;

    /// Which device a pane's content is on, when it is not the device that keeps
    /// the screen (`docs/local-aggregator.md` §6.5): a page holding several
    /// devices — droppen.app — puts a session of one beside a terminal of
    /// another. The server never resolves it (the web does, among the devices it
    /// holds), so it is kept like an id: a non-empty string of at most
    /// [`MAX_CONTENT_ID`] characters with no control or format characters. Absent, or
    /// unusable, the content is this device's.
    fn content_machine(&self) -> Option<&str>;

    /// `{kind: "plugin", plugin, pane, state?}`, rebuilt from checked values: the
    /// plugin a plugin id, the pane `^[a-z][a-z0-9-]{0,31}$`, and the state — the
    /// pane's own, opaque to the server — only when it is a flat object of strings,
    /// numbers, booleans and nulls of at most [`PLUGIN_PANE_STATE_BYTES`] as JSON.
    /// A state that is not is dropped, and the pane kept.
    fn plugin_content(&self) -> Option<PaneContent>;
}

impl ScreenContent for serde_json::Map<String, Value> {
    fn content_id(&self) -> Option<&str> {
        self.get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty() && id.chars().count() <= MAX_CONTENT_ID)
    }

    fn content_machine(&self) -> Option<&str> {
        self.get("machine").and_then(Value::as_str).filter(|machine| {
            !machine.is_empty() && machine.chars().count() <= MAX_CONTENT_ID && !machine.chars().any(|c| c.is_control() || is_format(c))
        })
    }

    fn plugin_content(&self) -> Option<PaneContent> {
        let plugin = self.get("plugin").and_then(Value::as_str).filter(|id| droppen_plugin_sdk::valid_id(id))?;
        let pane = self.get("pane").and_then(Value::as_str).filter(|pane| {
            let bytes = pane.as_bytes();
            (1..=32).contains(&bytes.len())
                && bytes[0].is_ascii_lowercase()
                && bytes.iter().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
        })?;
        let state = match self.get("state") {
            Some(Value::Object(state)) => {
                let flat = state
                    .values()
                    .all(|value| matches!(value, Value::String(_) | Value::Number(_) | Value::Bool(_) | Value::Null));
                let small = serde_json::to_string(state).is_ok_and(|text| text.len() <= PLUGIN_PANE_STATE_BYTES);
                (flat && small).then(|| state.clone())
            }
            _ => None,
        };
        Some(PaneContent::Plugin {
            plugin: plugin.to_owned(),
            pane: pane.to_owned(),
            state,
            machine: None,
        })
    }
}

/// Unicode's format characters (category Cf): the bidirectional controls,
/// the zero-width ones and the like, which draw nothing and can make one
/// string look like another. Never part of a device id.
fn is_format(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{0600}'..='\u{0605}'
            | '\u{061C}'
            | '\u{06DD}'
            | '\u{070F}'
            | '\u{0890}'..='\u{0891}'
            | '\u{08E2}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{110BD}'
            | '\u{110CD}'
            | '\u{13430}'..='\u{1343F}'
            | '\u{1BCA0}'..='\u{1BCA3}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0001}'
            | '\u{E0020}'..='\u{E007F}'
    )
}

/// The most a plugin pane's `state` may weigh, as JSON.
const PLUGIN_PANE_STATE_BYTES: usize = 2048;

/// What the sanitizers store, byte for byte: the `payload` column holds it and
/// builds of other versions read it back.
#[cfg(test)]
mod stored_bytes;

#[cfg(test)]
mod plugin_pane_tests;

#[cfg(test)]
mod file_pane_tests;
