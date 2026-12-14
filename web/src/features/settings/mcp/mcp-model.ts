/*
 * Pure domain helpers for Settings › MCP servers:
 * validation, URL cleartext detection, argument parsing, patch construction,
 * and status/signal classification. Zero DOM or React dependencies so every
 * rule is tested directly.
 */
import type { components } from "@/api/schema";
import type { TabSignal } from "@/features/settings/agents/agents-tabs";

export type McpServerInfo = components["schemas"]["McpServerInfo"];
export type McpServerList = components["schemas"]["McpServerList"];
export type McpServerUpdate = components["schemas"]["McpServerUpdate"];
export type McpHeaderInput = components["schemas"]["McpHeaderInput"];
export type McpServerCheck = components["schemas"]["McpServerCheck"];
export type McpServerCheckState = components["schemas"]["McpServerCheckState"];
export type McpTransport = components["schemas"]["McpTransport"];

/** Built-in MCP server id reserved for Droppen's local agent bus. */
export const RESERVED_MCP_SERVER_ID = "droppen-agents";
export const MAX_MCP_SERVER_ID = 64;
export const MAX_MCP_SERVERS = 32;
export const MIN_MCP_TIMEOUT_SECS = 1;
export const MAX_MCP_TIMEOUT_SECS = 300;
export const DEFAULT_MCP_TIMEOUT_SECS = 30;

const SLUG_RE = /^[a-z0-9][a-z0-9-]{0,63}$/;

export type SlugValidationError = "empty" | "format" | "reserved" | "duplicate";

/** Validate an MCP server slug id against the server's rules. */
export function validateMcpServerId(
  raw: string,
  takenIds?: ReadonlySet<string>,
): SlugValidationError | null {
  const id = raw.trim();
  if (!id) return "empty";
  if (!SLUG_RE.test(id)) return "format";
  if (id === RESERVED_MCP_SERVER_ID) return "reserved";
  if (takenIds?.has(id)) return "duplicate";
  return null;
}

/** Derive a valid slug suggestion from a human-readable display name. */
export function slugFromMcpName(name: string, takenIds?: ReadonlySet<string>): string {
  const base = name
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, MAX_MCP_SERVER_ID);
  if (!base) return "";
  const candidate = base === RESERVED_MCP_SERVER_ID ? `${base}-extra` : base;
  if (!takenIds?.has(candidate)) return candidate;
  for (let i = 2; i <= 99; i++) {
    const suffix = `-${i}`;
    const numbered = `${candidate.slice(0, MAX_MCP_SERVER_ID - suffix.length)}${suffix}`;
    if (!takenIds.has(numbered)) return numbered;
  }
  return candidate;
}

/** Whether `host` is a loopback address (`localhost`, `127.0.0.0/8`, `::1`). */
function isLoopbackHost(rawHost: string): boolean {
  const host = rawHost.toLowerCase().replace(/^\[|\]$/g, "");
  if (host === "localhost" || host.endsWith(".localhost") || host === "::1" || host === "0:0:0:0:0:0:0:1") {
    return true;
  }
  const ipv4 = /^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/.exec(host);
  if (!ipv4) return false;
  const octets = [Number(ipv4[1]), Number(ipv4[2]), Number(ipv4[3]), Number(ipv4[4])];
  return octets[0] === 127 && octets.every((n) => n >= 0 && n <= 255);
}

/**
 * True when `rawUrl` is a plain `http://` URL pointing at a non-loopback host,
 * meaning configured HTTP headers would travel in cleartext.
 */
export function isPlainHttpNonLoopback(rawUrl: string): boolean {
  const trimmed = rawUrl.trim();
  if (!trimmed) return false;
  try {
    const parsed = new URL(trimmed);
    if (parsed.protocol !== "http:") return false;
    return parsed.hostname.length > 0 && !isLoopbackHost(parsed.hostname);
  } catch {
    return false;
  }
}

export type UrlValidationError = "empty" | "invalid" | "scheme" | "userinfo";

/** Client-side validation for an HTTP MCP endpoint URL. */
export function validateMcpUrl(rawUrl: string): UrlValidationError | null {
  const trimmed = rawUrl.trim();
  if (!trimmed) return "empty";
  if (/\s/.test(trimmed)) return "invalid";
  let parsed: URL;
  try {
    parsed = new URL(trimmed);
  } catch {
    return "invalid";
  }
  if (parsed.protocol !== "http:" && parsed.protocol !== "https:") return "scheme";
  if (!parsed.hostname) return "invalid";
  if (parsed.username || parsed.password) return "userinfo";
  return null;
}

/** Format a stdio command summary for a list row, falling back to `argsCount` on cloud views. */
export function formatStdioTarget(
  server: Pick<McpServerInfo, "command" | "args" | "argsCount">,
): { text: string; hiddenArgsCount: number } {
  const command = server.command ?? "";
  if (server.args && server.args.length > 0) {
    return { text: [command, ...server.args].join(" "), hiddenArgsCount: 0 };
  }
  if (server.args === undefined && (server.argsCount ?? 0) > 0) {
    return { text: command, hiddenArgsCount: server.argsCount ?? 0 };
  }
  return { text: command, hiddenArgsCount: 0 };
}

/**
 * True when an environment block contains at least one non-blank, non-comment
 * (`#`) line, matching the server's `parse_env_block` semantics.
 */
export function hasEffectiveEnvEntries(raw: string): boolean {
  const text = raw.replace(/^\uFEFF/, "");
  return text.split(/\r?\n/).some((line) => {
    const trimmed = line.trim();
    return trimmed.length > 0 && !trimmed.startsWith("#");
  });
}

export type TimeoutValidationError = "invalid";

/** Parse an optional timeout input (`1..=300` integer seconds; blank means unset/default). */
export function parseMcpTimeout(raw: string): { value: number | null; error: TimeoutValidationError | null } {
  const trimmed = raw.trim();
  if (!trimmed) return { value: null, error: null };
  if (!/^\d+$/.test(trimmed)) return { value: null, error: "invalid" };
  const n = Number(trimmed);
  if (!Number.isSafeInteger(n) || n < MIN_MCP_TIMEOUT_SECS || n > MAX_MCP_TIMEOUT_SECS) {
    return { value: null, error: "invalid" };
  }
  return { value: n, error: null };
}

export interface HeaderDraftRow {
  id: string;
  name: string;
  value: string;
}

export interface ArgDraftRow {
  id: string;
  value: string;
}

export type HeadersMode = "keep" | "replace" | "clear";
export type ArgsMode = "keep" | "replace" | "clear";
export type EnvMode = "keep" | "replace" | "clear";

export interface McpFormDraft {
  id: string;
  name: string;
  transport: McpTransport;
  agents: string[];
  timeoutText: string;
  // HTTP fields
  url: string;
  urlDirty: boolean;
  headersMode: HeadersMode;
  headers: HeaderDraftRow[];
  // stdio fields
  command: string;
  argsMode: ArgsMode;
  args: ArgDraftRow[];
  envMode: EnvMode;
  envText: string;
}

/** Normalize a list of agent ids: trim, drop empties, deduplicate preserving order. */
export function normalizeAgents(agents: readonly string[]): string[] {
  const seen = new Set<string>();
  const out: string[] = [];
  for (const raw of agents) {
    const id = raw.trim();
    if (!id || seen.has(id)) continue;
    seen.add(id);
    out.push(id);
  }
  return out;
}

export interface McpAgentOption {
  id: string;
  name: string;
}

export interface ResolvedMcpAgentOption {
  id: string;
  name: string;
  /**
   * True when a pre-existing custom ACP agent uses a built-in id (`claude`,
   * `codex`, or `agy`). Server-side matching restricts that id to the custom
   * ACP agent rather than native sessions until it is removed.
   */
  legacyCustomAcp: boolean;
}

/** Built-in non-chat session types supported by extra MCP servers. */
export const BUILTIN_MCP_AGENTS: readonly McpAgentOption[] = [
  { id: "claude", name: "Claude Code" },
  { id: "codex", name: "Codex" },
  { id: "agy", name: "Antigravity" },
];

/**
 * Build the ordered list of selectable agent options for MCP scope pickers and
 * row badges, preserving one entry per id. If a legacy custom ACP agent uses a
 * built-in id (`claude`, `codex`, or `agy`), that entry is marked as
 * `legacyCustomAcp: true` instead of rendering duplicate checkboxes.
 */
export function resolveMcpAgentOptions(
  availableAgents: readonly McpAgentOption[],
  selectedIds: readonly string[] = [],
): ResolvedMcpAgentOption[] {
  const customById = new Map<string, McpAgentOption>();
  for (const opt of availableAgents) {
    const id = opt.id.trim();
    if (!id || customById.has(id)) continue;
    customById.set(id, { id, name: opt.name.trim() || id });
  }

  const resolved: ResolvedMcpAgentOption[] = [];
  const seen = new Set<string>();

  for (const builtin of BUILTIN_MCP_AGENTS) {
    const legacy = customById.get(builtin.id);
    if (legacy) {
      resolved.push({ id: builtin.id, name: legacy.name, legacyCustomAcp: true });
    } else {
      resolved.push({ id: builtin.id, name: builtin.name, legacyCustomAcp: false });
    }
    seen.add(builtin.id);
  }

  for (const opt of customById.values()) {
    if (seen.has(opt.id)) continue;
    resolved.push({ id: opt.id, name: opt.name, legacyCustomAcp: false });
    seen.add(opt.id);
  }

  for (const id of normalizeAgents(selectedIds)) {
    if (seen.has(id)) continue;
    resolved.push({ id, name: id, legacyCustomAcp: false });
    seen.add(id);
  }

  return resolved;
}

/** Lookup map of resolved MCP agent options keyed by id. */
export function resolveMcpAgentMap(
  availableAgents: readonly McpAgentOption[],
  selectedIds: readonly string[] = [],
): ReadonlyMap<string, ResolvedMcpAgentOption> {
  return new Map(resolveMcpAgentOptions(availableAgents, selectedIds).map((opt) => [opt.id, opt]));
}

/** Human-readable badge text for a configured agent scope id. */
export function formatMcpAgentLabel(
  id: string,
  resolvedAgents: ReadonlyMap<string, ResolvedMcpAgentOption>,
  customAcpTag: string,
): string {
  const opt = resolvedAgents.get(id);
  if (!opt) return id;
  if (opt.legacyCustomAcp) {
    return opt.name === opt.id
      ? `${opt.id} (${customAcpTag})`
      : `${opt.name} (${opt.id} · ${customAcpTag})`;
  }
  return opt.name;
}

function sameStringList(a: readonly string[], b: readonly string[]): boolean {
  return a.length === b.length && a.every((v, i) => v === b[i]);
}

/** Validate editable HTTP header rows (skipping fully blank/whitespace-only rows). */
export function collectHeaderInputs(rows: readonly HeaderDraftRow[]): {
  headers: McpHeaderInput[];
  incomplete: boolean;
} {
  const headers: McpHeaderInput[] = [];
  let incomplete = false;
  for (const row of rows) {
    const name = row.name.trim();
    const value = row.value.trim();
    if (!name && !value) continue;
    if (!name || !value) {
      incomplete = true;
      continue;
    }
    headers.push({ name, value });
  }
  return { headers, incomplete };
}

/**
 * Validate editable stdio argument rows: reject empty (`""`) rows while
 * preserving every non-empty argument verbatim (no trimming or splitting).
 */
export function collectArgInputs(rows: readonly ArgDraftRow[]): {
  args: string[];
  hasEmpty: boolean;
} {
  const args: string[] = [];
  let hasEmpty = false;
  for (const row of rows) {
    if (row.value === "") {
      hasEmpty = true;
      continue;
    }
    args.push(row.value);
  }
  return { args, hasEmpty };
}

/**
 * Build a `PUT /api/mcp-servers/{id}` request body honoring strict patch
 * semantics:
 * - On edit, untouched credential fields (`url`, `headers`, `env`) and untouched
 *   `args` are OMITTED so stored secrets and cloud-hidden args are never wiped.
 * - Explicit `null` is NEVER emitted for `url`, `headers`, or `env`.
 * - `timeoutSecs: null` is emitted only when clearing an existing timeout back
 *   to the default.
 */
export function buildMcpServerPatch(
  draft: McpFormDraft,
  existing: McpServerInfo | null,
): McpServerUpdate {
  const agents = normalizeAgents(draft.agents);
  const timeout = parseMcpTimeout(draft.timeoutText);
  const trimmedName = draft.name.trim();

  if (!existing) {
    const body: McpServerUpdate = {
      transport: draft.transport,
      enabled: true,
      agents,
    };
    if (trimmedName) body.name = trimmedName;
    if (timeout.value !== null) body.timeoutSecs = timeout.value;

    if (draft.transport === "http") {
      body.url = draft.url.trim();
      const { headers } = collectHeaderInputs(draft.headers);
      if (headers.length > 0) body.headers = headers;
    } else {
      body.command = draft.command.trim();
      const { args } = collectArgInputs(draft.args);
      if (args.length > 0) body.args = args;
      if (hasEffectiveEnvEntries(draft.envText)) body.env = draft.envText;
    }
    return body;
  }

  const body: McpServerUpdate = {};

  if (trimmedName !== existing.name) {
    body.name = trimmedName;
  }
  if (!sameStringList(agents, existing.agents)) {
    body.agents = agents;
  }
  const existingTimeout = existing.timeoutSecs ?? null;
  if (timeout.value !== existingTimeout) {
    body.timeoutSecs = timeout.value;
  }

  if (existing.transport === "http") {
    const trimmedUrl = draft.url.trim();
    if (draft.urlDirty && trimmedUrl !== (existing.url ?? "")) {
      body.url = trimmedUrl;
    }
    if (draft.headersMode === "clear") {
      body.headers = [];
    } else if (draft.headersMode === "replace") {
      const { headers } = collectHeaderInputs(draft.headers);
      if (headers.length > 0) {
        body.headers = headers;
      }
    }
  } else {
    const trimmedCommand = draft.command.trim();
    if (trimmedCommand !== (existing.command ?? "")) {
      body.command = trimmedCommand;
    }
    if (existing.args === undefined) {
      if (draft.argsMode === "clear") {
        body.args = [];
      } else if (draft.argsMode === "replace") {
        const { args } = collectArgInputs(draft.args);
        if (args.length > 0) {
          body.args = args;
        }
      }
    } else {
      const { args: nextArgs } = collectArgInputs(draft.args);
      if (!sameStringList(nextArgs, existing.args)) {
        body.args = nextArgs;
      }
    }
    if (draft.envMode === "clear") {
      body.env = "";
    } else if (draft.envMode === "replace" && hasEffectiveEnvEntries(draft.envText)) {
      body.env = draft.envText;
    }
  }

  return body;
}

/** Whether a patch body carries at least one field to save. */
export function hasPatchChanges(patch: McpServerUpdate): boolean {
  return Object.keys(patch).length > 0;
}

/** Whether a connectivity check ended in a non-ready state. */
export function mcpCheckFailed(check: McpServerCheck | null | undefined): boolean {
  return !!check && check.state !== "ready";
}

export type McpServerStatus =
  | { kind: "unchecked" }
  | { kind: "checking" }
  | { kind: McpServerCheckState; check: McpServerCheck };

export function mcpServerStatus(
  check: McpServerCheck | null | undefined,
  checking = false,
): McpServerStatus {
  if (checking) return { kind: "checking" };
  if (!check) return { kind: "unchecked" };
  return { kind: check.state, check };
}

/** Section header signal: enabled MCP servers whose last check failed. */
export function mcpSignal(servers: readonly McpServerInfo[] | undefined): TabSignal {
  return {
    warn: 0,
    danger: (servers ?? []).filter((server) => server.enabled && mcpCheckFailed(server.lastCheck)).length,
  };
}
