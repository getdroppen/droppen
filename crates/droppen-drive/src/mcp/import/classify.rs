//! Entry classification, loop prevention, template detection, and lossless
//! env-block encoding for Claude Code `mcpServers` entries.

use std::fmt;
use std::path::Path;

use gotcha::axum::http::header::{HeaderName, HeaderValue};
use serde_json::{Map, Value};

use droppen_base::env_block::{is_env_name, DENIED_ENV_KEYS};

use super::{McpImportUnsupportedReason, McpImportWarning, MAX_IMPORT_RAW_NAME};
use crate::mcp::is_loopback_url;
use crate::mcp::store::{
    mask_url_query, parse_env, validate_args, validate_command, validate_headers, validate_url, McpHeaderInput, McpTransport, DENIED_HEADERS,
    DENIED_MCP_ENV_KEYS, MAX_ARGS, MAX_COMMAND, MAX_HEADERS, MAX_HEADER_VALUE, MAX_SERVER_ID, RESERVED_SERVER_ID,
};

/// Private raw transport configuration read from `.claude.json`.
/// Implements manual redacted [`fmt::Debug`] so credentials never format into logs.
#[derive(Clone)]
pub(super) enum RawTransport {
    Http {
        url: String,
        headers: Vec<McpHeaderInput>,
    },
    Stdio {
        command: String,
        args: Vec<String>,
        env_block: String,
        env_names: Vec<String>,
    },
}

impl fmt::Debug for RawTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Http { url, headers } => {
                let header_names: Vec<&str> = headers.iter().map(|h| h.name.as_str()).collect();
                f.debug_struct("RawTransport::Http")
                    .field("url", &mask_url_query(url))
                    .field("header_names", &header_names)
                    .finish()
            }
            Self::Stdio {
                command, args, env_names, ..
            } => f
                .debug_struct("RawTransport::Stdio")
                .field("command", command)
                .field("args_count", &args.len())
                .field("env_names", env_names)
                .finish(),
        }
    }
}

/// Validated raw server ready to convert into `McpServerUpdate`.
#[derive(Clone)]
pub(super) struct RawServer {
    pub(super) disabled: bool,
    pub(super) transport: RawTransport,
}

impl fmt::Debug for RawServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RawServer")
            .field("disabled", &self.disabled)
            .field("transport", &self.transport)
            .finish()
    }
}

/// Classified candidate entry (either importable with `raw: Some(...)`, or unsupported).
#[derive(Clone)]
pub(super) struct CandidateEntry {
    pub(super) display_raw_name: String,
    pub(super) suggested_id: String,
    pub(super) suggested_enabled: bool,
    pub(super) transport: Option<McpTransport>,
    pub(super) masked_url: Option<String>,
    pub(super) header_names: Vec<String>,
    pub(super) command: Option<String>,
    pub(super) args_count: Option<u32>,
    pub(super) env_names: Vec<String>,
    pub(super) warnings: Vec<McpImportWarning>,
    pub(super) unsupported_reason: Option<McpImportUnsupportedReason>,
    pub(super) raw: Option<RawServer>,
}

/// Outcome of classifying one JSON entry under `mcpServers`.
#[derive(Clone)]
pub(super) enum EntryDisposition {
    /// Built-in or self-loop entry: omitted from discovery, refused with `400` on direct import.
    HardSkipped,
    /// Candidate entry (boxed to keep enum size small).
    Candidate(Box<CandidateEntry>),
}

impl fmt::Debug for EntryDisposition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::HardSkipped => f.write_str("EntryDisposition::HardSkipped"),
            Self::Candidate(cand) => f
                .debug_struct("EntryDisposition::Candidate")
                .field("raw_name", &cand.display_raw_name)
                .field("suggested_id", &cand.suggested_id)
                .field("transport", &cand.transport)
                .field("unsupported_reason", &cand.unsupported_reason)
                .finish_non_exhaustive(),
        }
    }
}

/// Secret-free metadata extracted from one `mcpServers` JSON entry before
/// finalizing its importability disposition.
struct CandidatePreview {
    display_raw_name: String,
    suggested_id: String,
    suggested_enabled: bool,
    transport: Option<McpTransport>,
    masked_url: Option<String>,
    header_names: Vec<String>,
    command: Option<String>,
    args_count: Option<u32>,
    env_names: Vec<String>,
}

impl CandidatePreview {
    fn minimal(raw_name: &str, suggested_id: String) -> Self {
        Self {
            display_raw_name: clip_raw_name(raw_name),
            suggested_id,
            suggested_enabled: true,
            transport: None,
            masked_url: None,
            header_names: Vec::new(),
            command: None,
            args_count: None,
            env_names: Vec::new(),
        }
    }

    fn from_object(raw_name: &str, suggested_id: String, suggested_enabled: bool, obj: &Map<String, Value>) -> Self {
        let transport = detect_transport(obj);
        let masked_url = obj
            .get("url")
            .and_then(Value::as_str)
            .filter(|raw| validate_url(raw).is_ok())
            .map(mask_url_query);
        let command = obj
            .get("command")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|cmd| !cmd.is_empty() && cmd.len() <= MAX_COMMAND && !cmd.contains(['\n', '\r', '\0']))
            .map(str::to_string);
        let args_count = obj
            .get("args")
            .and_then(Value::as_array)
            .map(|arr| u32::try_from(arr.len()).unwrap_or(u32::MAX));
        Self {
            display_raw_name: clip_raw_name(raw_name),
            suggested_id,
            suggested_enabled,
            transport,
            masked_url,
            header_names: extract_safe_header_names(obj),
            command,
            args_count,
            env_names: extract_safe_env_names(obj),
        }
    }

    fn into_unsupported(self, reason: McpImportUnsupportedReason) -> EntryDisposition {
        EntryDisposition::Candidate(Box::new(CandidateEntry {
            display_raw_name: self.display_raw_name,
            suggested_id: self.suggested_id,
            suggested_enabled: self.suggested_enabled,
            transport: self.transport,
            masked_url: self.masked_url,
            header_names: self.header_names,
            command: self.command,
            args_count: self.args_count,
            env_names: self.env_names,
            warnings: Vec::new(),
            unsupported_reason: Some(reason),
            raw: None,
        }))
    }

    fn into_importable(self, transport: McpTransport, raw: RawServer, warnings: Vec<McpImportWarning>) -> EntryDisposition {
        let (masked_url, command, args_count) = match &raw.transport {
            RawTransport::Http { url, .. } => (Some(mask_url_query(url)), None, None),
            RawTransport::Stdio { command, args, .. } => (None, Some(command.clone()), Some(u32::try_from(args.len()).unwrap_or(u32::MAX))),
        };
        EntryDisposition::Candidate(Box::new(CandidateEntry {
            display_raw_name: self.display_raw_name,
            suggested_id: self.suggested_id,
            suggested_enabled: self.suggested_enabled,
            transport: Some(transport),
            masked_url,
            header_names: self.header_names,
            command,
            args_count,
            env_names: self.env_names,
            warnings,
            unsupported_reason: None,
            raw: Some(raw),
        }))
    }
}

/// Classify one JSON entry under top-level `mcpServers`.
pub(super) fn classify_entry(raw_name: &str, value: &Value) -> EntryDisposition {
    if is_reserved_raw_name(raw_name) {
        return EntryDisposition::HardSkipped;
    }

    let suggested_id = suggest_id(raw_name);
    if suggested_id == RESERVED_SERVER_ID {
        return EntryDisposition::HardSkipped;
    }

    let Some(obj) = value.as_object() else {
        return CandidatePreview::minimal(raw_name, suggested_id).into_unsupported(McpImportUnsupportedReason::InvalidConfig);
    };

    if entry_is_self_loop(obj) {
        return EntryDisposition::HardSkipped;
    }

    let (disabled, disabled_valid) = match obj.get("disabled") {
        None | Some(Value::Null) => (false, true),
        Some(Value::Bool(b)) => (*b, true),
        Some(_) => (false, false),
    };
    let preview = CandidatePreview::from_object(raw_name, suggested_id, !disabled, obj);

    if raw_name.is_empty() || raw_name.len() > MAX_IMPORT_RAW_NAME || raw_name.chars().any(char::is_control) || preview.suggested_id.is_empty() {
        return preview.into_unsupported(McpImportUnsupportedReason::InvalidName);
    }

    let Some(transport) = preview.transport else {
        return preview.into_unsupported(McpImportUnsupportedReason::UnsupportedTransport);
    };

    if let Some(reason) = check_common_incompatibilities(obj, transport, disabled_valid) {
        return preview.into_unsupported(reason);
    }

    match build_raw_transport(obj, transport) {
        Ok((raw_transport, warnings)) => preview.into_importable(
            transport,
            RawServer {
                disabled,
                transport: raw_transport,
            },
            warnings,
        ),
        Err(reason) => preview.into_unsupported(reason),
    }
}

fn check_common_incompatibilities(obj: &Map<String, Value>, transport: McpTransport, disabled_valid: bool) -> Option<McpImportUnsupportedReason> {
    if obj.get("oauth").is_some_and(|v| !v.is_null()) {
        return Some(McpImportUnsupportedReason::OauthUnsupported);
    }
    if obj.get("cwd").is_some_and(|v| !v.is_null()) || obj.get("headersHelper").is_some_and(|v| !v.is_null()) {
        return Some(McpImportUnsupportedReason::UnsupportedField);
    }
    if !disabled_valid {
        return Some(McpImportUnsupportedReason::InvalidConfig);
    }
    match transport {
        McpTransport::Http => {
            if obj.get("command").is_some_and(|v| !v.is_null())
                || obj.get("args").is_some_and(|v| !v.is_null())
                || obj.get("env").is_some_and(|v| !v.is_null())
            {
                return Some(McpImportUnsupportedReason::InvalidConfig);
            }
        }
        McpTransport::Stdio => {
            if obj.get("url").is_some_and(|v| !v.is_null()) || obj.get("headers").is_some_and(|v| !v.is_null()) {
                return Some(McpImportUnsupportedReason::InvalidConfig);
            }
        }
    }
    if entry_has_env_template(obj) {
        return Some(McpImportUnsupportedReason::EnvTemplateUnsupported);
    }
    None
}

fn build_raw_transport(
    obj: &Map<String, Value>,
    transport: McpTransport,
) -> Result<(RawTransport, Vec<McpImportWarning>), McpImportUnsupportedReason> {
    match transport {
        McpTransport::Http => build_http_transport(obj),
        McpTransport::Stdio => build_stdio_transport(obj),
    }
}

fn build_http_transport(obj: &Map<String, Value>) -> Result<(RawTransport, Vec<McpImportWarning>), McpImportUnsupportedReason> {
    let raw_url = obj.get("url").and_then(Value::as_str).ok_or(McpImportUnsupportedReason::InvalidUrl)?;
    let url = validate_url(raw_url).map_err(|_| McpImportUnsupportedReason::InvalidUrl)?;
    let headers = parse_http_headers(obj.get("headers"))?;

    let mut warnings = Vec::new();
    if let Ok(parsed) = reqwest::Url::parse(&url) {
        if parsed.scheme() == "http" && !is_loopback_url(&url) {
            warnings.push(McpImportWarning::CleartextHttp);
        }
    }
    Ok((RawTransport::Http { url, headers }, warnings))
}

fn parse_http_headers(value: Option<&Value>) -> Result<Vec<McpHeaderInput>, McpImportUnsupportedReason> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    if value.is_null() {
        return Ok(Vec::new());
    }
    let map = value.as_object().ok_or(McpImportUnsupportedReason::InvalidHeaders)?;
    if map.len() > MAX_HEADERS {
        return Err(McpImportUnsupportedReason::InvalidHeaders);
    }
    let mut inputs = Vec::with_capacity(map.len());
    for (name, val) in map {
        let Some(val_str) = val.as_str() else {
            return Err(McpImportUnsupportedReason::InvalidHeaders);
        };
        let trimmed_name = name.trim();
        if trimmed_name.is_empty() || trimmed_name.contains(['\r', '\n', '\0']) {
            return Err(McpImportUnsupportedReason::InvalidHeaders);
        }
        let parsed_name = HeaderName::from_bytes(trimmed_name.as_bytes()).map_err(|_| McpImportUnsupportedReason::InvalidHeaders)?;
        if DENIED_HEADERS.contains(&parsed_name.as_str()) {
            return Err(McpImportUnsupportedReason::DeniedHeader);
        }
        let trimmed_val = val_str.trim();
        if trimmed_val.len() > MAX_HEADER_VALUE || trimmed_val.contains(['\r', '\n', '\0']) || HeaderValue::from_str(trimmed_val).is_err() {
            return Err(McpImportUnsupportedReason::InvalidHeaders);
        }
        inputs.push(McpHeaderInput {
            name: trimmed_name.to_string(),
            value: trimmed_val.to_string(),
        });
    }
    validate_headers(&inputs).map_err(|_| McpImportUnsupportedReason::InvalidHeaders)?;
    Ok(inputs)
}

fn build_stdio_transport(obj: &Map<String, Value>) -> Result<(RawTransport, Vec<McpImportWarning>), McpImportUnsupportedReason> {
    let raw_cmd = obj
        .get("command")
        .and_then(Value::as_str)
        .ok_or(McpImportUnsupportedReason::InvalidCommand)?;
    let command = validate_command(raw_cmd).map_err(|_| McpImportUnsupportedReason::InvalidCommand)?;
    let args = parse_stdio_args(obj.get("args"))?;
    let (env_block, env_names) = parse_stdio_env(obj.get("env"))?;
    Ok((
        RawTransport::Stdio {
            command,
            args,
            env_block,
            env_names,
        },
        vec![McpImportWarning::StdioExec],
    ))
}

fn parse_stdio_args(value: Option<&Value>) -> Result<Vec<String>, McpImportUnsupportedReason> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    if value.is_null() {
        return Ok(Vec::new());
    }
    let arr = value.as_array().ok_or(McpImportUnsupportedReason::InvalidArgs)?;
    if arr.len() > MAX_ARGS {
        return Err(McpImportUnsupportedReason::InvalidArgs);
    }
    let mut args = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(text) = item.as_str() else {
            return Err(McpImportUnsupportedReason::InvalidArgs);
        };
        args.push(text.to_string());
    }
    validate_args(&args).map_err(|_| McpImportUnsupportedReason::InvalidArgs)
}

fn parse_stdio_env(value: Option<&Value>) -> Result<(String, Vec<String>), McpImportUnsupportedReason> {
    let Some(value) = value else {
        return Ok((String::new(), Vec::new()));
    };
    if value.is_null() {
        return Ok((String::new(), Vec::new()));
    }
    let map = value.as_object().ok_or(McpImportUnsupportedReason::InvalidEnv)?;
    let mut pairs = Vec::with_capacity(map.len());
    let mut names = Vec::with_capacity(map.len());
    for (key, val) in map {
        let Some(val_str) = val.as_str() else {
            return Err(McpImportUnsupportedReason::InvalidEnv);
        };
        if !is_env_name(key) {
            return Err(McpImportUnsupportedReason::InvalidEnv);
        }
        if DENIED_ENV_KEYS.contains(&key.as_str()) || DENIED_MCP_ENV_KEYS.contains(&key.as_str()) {
            return Err(McpImportUnsupportedReason::DeniedEnvKey);
        }
        if val_str.contains(['\n', '\r', '\0']) {
            return Err(McpImportUnsupportedReason::InvalidEnv);
        }
        pairs.push((key.clone(), val_str.to_string()));
        names.push(key.clone());
    }
    let block = encode_env_block(&pairs)?;
    Ok((block, names))
}

/// Encode `(key, value)` pairs into a `KEY=VALUE` block that round-trips
/// losslessly through `droppen_base::env_block::parse_env_block` and `store::parse_env`.
pub(super) fn encode_env_block(pairs: &[(String, String)]) -> Result<String, McpImportUnsupportedReason> {
    if pairs.is_empty() {
        return Ok(String::new());
    }
    let mut lines = Vec::with_capacity(pairs.len());
    for (key, value) in pairs {
        let line = if value.len() >= 2 && value.starts_with('"') && value.ends_with('"') {
            format!("{key}='{value}'")
        } else if (value.len() >= 2 && value.starts_with('\'') && value.ends_with('\'')) || value.trim() != value {
            format!("{key}=\"{value}\"")
        } else {
            format!("{key}={value}")
        };
        lines.push(line);
    }
    let block = lines.join("\n");
    let round_tripped = parse_env(&block).map_err(|_| McpImportUnsupportedReason::InvalidEnv)?;
    let exact_match = round_tripped.len() == pairs.len()
        && round_tripped
            .iter()
            .zip(pairs.iter())
            .all(|(parsed, (k, v))| parsed.key == *k && parsed.value == *v);
    if !exact_match {
        return Err(McpImportUnsupportedReason::InvalidEnv);
    }
    Ok(block)
}

fn detect_transport(obj: &Map<String, Value>) -> Option<McpTransport> {
    match obj.get("type") {
        Some(Value::String(kind)) => match kind.as_str() {
            "http" => Some(McpTransport::Http),
            "stdio" => Some(McpTransport::Stdio),
            _ => None,
        },
        None | Some(Value::Null) => {
            let has_cmd = obj.get("command").is_some_and(|v| !v.is_null());
            let has_url = obj.get("url").is_some_and(|v| !v.is_null());
            match (has_cmd, has_url) {
                (true, false) => Some(McpTransport::Stdio),
                (false, true) => Some(McpTransport::Http),
                _ => None,
            }
        }
        Some(_) => None,
    }
}

fn extract_safe_header_names(obj: &Map<String, Value>) -> Vec<String> {
    let Some(map) = obj.get("headers").and_then(Value::as_object) else {
        return Vec::new();
    };
    map.keys()
        .map(|k| k.trim())
        .filter(|k| !k.is_empty() && k.len() <= 128 && HeaderName::from_bytes(k.as_bytes()).is_ok())
        .map(str::to_string)
        .collect()
}

fn extract_safe_env_names(obj: &Map<String, Value>) -> Vec<String> {
    let Some(map) = obj.get("env").and_then(Value::as_object) else {
        return Vec::new();
    };
    map.keys().filter(|k| is_env_name(k)).cloned().collect()
}

fn entry_has_env_template(obj: &Map<String, Value>) -> bool {
    let string_fields = ["url", "command"];
    if string_fields.iter().filter_map(|k| obj.get(*k)?.as_str()).any(contains_env_template) {
        return true;
    }
    if let Some(arr) = obj.get("args").and_then(Value::as_array) {
        if arr.iter().filter_map(Value::as_str).any(contains_env_template) {
            return true;
        }
    }
    for map_field in ["headers", "env"] {
        if let Some(map) = obj.get(map_field).and_then(Value::as_object) {
            if map
                .iter()
                .any(|(k, v)| contains_env_template(k) || v.as_str().is_some_and(contains_env_template))
            {
                return true;
            }
        }
    }
    false
}

/// Detect Claude Code's unexpanded `${VAR}` / `${VAR:-default}` variable templates.
pub(super) fn contains_env_template(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i + 3 < bytes.len() {
        if bytes[i] == b'$' && bytes[i + 1] == b'{' {
            let start = i + 2;
            let first = bytes[start];
            if first.is_ascii_alphabetic() || first == b'_' {
                let mut j = start + 1;
                while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_') {
                    j += 1;
                }
                if j < bytes.len() && (bytes[j] == b'}' || (bytes[j] == b':' && bytes[j..].contains(&b'}'))) {
                    return true;
                }
            }
        }
        i += 1;
    }
    false
}

fn entry_is_self_loop(obj: &Map<String, Value>) -> bool {
    if let Some(url) = obj.get("url").and_then(Value::as_str) {
        if is_loopback_proxy_url(url) {
            return true;
        }
    }
    if let Some(cmd) = obj.get("command").and_then(Value::as_str) {
        let args: Vec<String> = obj
            .get("args")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(Value::as_str).map(str::to_string).collect())
            .unwrap_or_default();
        if is_self_mcp_loop(cmd, &args) {
            return true;
        }
    }
    false
}

pub(super) fn is_reserved_raw_name(raw_name: &str) -> bool {
    let lower = raw_name.trim().to_ascii_lowercase();
    lower == RESERVED_SERVER_ID || lower == "droppen_agents"
}

fn command_stem(cmd: &str) -> String {
    let trimmed = cmd.trim();
    let file_name = Path::new(trimmed).file_name().and_then(|s| s.to_str()).unwrap_or(trimmed);
    let stem = file_name
        .strip_suffix(".exe")
        .or_else(|| file_name.strip_suffix(".EXE"))
        .unwrap_or(file_name);
    stem.to_ascii_lowercase()
}

/// Unwrap leading `env` / `/usr/bin/env` wrappers (including `KEY=VAL`, `-S`,
/// `-u`, `-C`, `-i`, `--`) to recover the underlying executable and its args.
fn unwrap_env_command(command: &str, args: &[String]) -> Option<(String, Vec<String>)> {
    let mut cmd = command.trim().to_string();
    let mut rest = args.to_vec();
    for _ in 0..8 {
        if command_stem(&cmd) != "env" {
            return Some((cmd, rest));
        }
        let mut idx = 0;
        let mut stop_flags = false;
        let mut split_expansions = 0;
        let mut next_cmd: Option<String> = None;
        let mut tail: Vec<String> = Vec::new();
        while idx < rest.len() {
            let tok = rest[idx].trim();
            if !stop_flags {
                if tok == "--" {
                    stop_flags = true;
                    idx += 1;
                    continue;
                }
                if tok == "-S" || tok == "--split-string" {
                    if split_expansions >= 8 {
                        return None;
                    }
                    let split_val = rest.get(idx + 1)?;
                    split_expansions += 1;
                    let mut expanded: Vec<String> = split_val.split_whitespace().map(str::to_string).collect();
                    expanded.extend_from_slice(&rest[idx + 2..]);
                    rest = expanded;
                    idx = 0;
                    continue;
                }
                if let Some(split_val) = tok.strip_prefix("--split-string=").or_else(|| tok.strip_prefix("-S")) {
                    if !split_val.is_empty() {
                        if split_expansions >= 8 {
                            return None;
                        }
                        split_expansions += 1;
                        let mut expanded: Vec<String> = split_val.split_whitespace().map(str::to_string).collect();
                        expanded.extend_from_slice(&rest[idx + 1..]);
                        rest = expanded;
                        idx = 0;
                        continue;
                    }
                }
                if matches!(tok, "-u" | "--unset" | "-C" | "--chdir") {
                    idx += 2;
                    continue;
                }
                if tok.starts_with('-') && tok != "-" {
                    idx += 1;
                    continue;
                }
            }
            if let Some((k, _)) = tok.split_once('=') {
                if !k.is_empty() {
                    idx += 1;
                    continue;
                }
            }
            next_cmd = Some(tok.to_string());
            tail = rest[idx + 1..].to_vec();
            break;
        }
        let unwrapped = next_cmd?;
        cmd = unwrapped;
        rest = tail;
    }
    Some((cmd, rest))
}

fn is_self_binary(cmd: &str) -> bool {
    let trimmed = cmd.trim();
    if trimmed.is_empty() {
        return false;
    }
    if matches!(
        command_stem(trimmed).as_str(),
        "droppen" | "droppen-server" | "remote-hand" | "remote-hand-server"
    ) {
        return true;
    }
    if let Ok(exe) = std::env::current_exe() {
        let cmd_path = Path::new(trimmed);
        if cmd_path == exe {
            return true;
        }
        if let (Ok(canon_cmd), Ok(canon_exe)) = (std::fs::canonicalize(cmd_path), std::fs::canonicalize(&exe)) {
            if canon_cmd == canon_exe {
                return true;
            }
        }
    }
    false
}

fn is_self_mcp_loop(command: &str, args: &[String]) -> bool {
    let Some((effective_cmd, effective_args)) = unwrap_env_command(command, args) else {
        return false;
    };
    if !effective_args.iter().any(|arg| matches!(arg.trim(), "mcp-agents" | "mcp-bridge")) {
        return false;
    }
    is_self_binary(&effective_cmd)
}

fn is_loopback_proxy_url(url: &str) -> bool {
    let trimmed = url.trim();
    if !is_loopback_url(trimmed) {
        return false;
    }
    let Ok(parsed) = reqwest::Url::parse(trimmed) else {
        return false;
    };
    let path = parsed.path();
    path == "/api/mcp-proxy" || path.starts_with("/api/mcp-proxy/")
}

/// Normalize an arbitrary Claude Code server name into a valid Droppen slug id.
pub(super) fn suggest_id(raw_name: &str) -> String {
    let mut out = String::with_capacity(raw_name.len().min(MAX_SERVER_ID));
    let mut prev_dash = true;
    for ch in raw_name.chars() {
        if ch.is_ascii_alphanumeric() {
            if out.len() >= MAX_SERVER_ID {
                break;
            }
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && out.len() < MAX_SERVER_ID {
            out.push('-');
            prev_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

fn clip_raw_name(raw_name: &str) -> String {
    if raw_name.len() <= MAX_IMPORT_RAW_NAME {
        return raw_name.to_string();
    }
    let mut end = MAX_IMPORT_RAW_NAME;
    while end > 0 && !raw_name.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\u{2026}", &raw_name[..end])
}
