import type { components } from "@/api/schema";

type ComposerPrefs = components["schemas"]["ComposerPrefs"];
type ModelInfo = components["schemas"]["ModelInfo"];
type ModelList = components["schemas"]["ModelList"];

export type SessionSource = "claude" | "codex" | "agy" | "acp";

/** The CLIs an instant chat runs on; ACP and Antigravity have no instant chats. */
export type ChatSource = "claude" | "codex";

/** Whether `value` names an agent a session can run on. */
export function isSessionSource(value: unknown): value is SessionSource {
  return value === "claude" || value === "codex" || value === "agy" || value === "acp";
}

/** The agent a new session runs on: a CLI, or one configured ACP agent by id. */
export interface SessionAgent {
  source: SessionSource;
  /** The ACP agent's id when `source` is `acp`; `null` is none picked yet. */
  acpAgent: string | null;
}

/** An ACP agent id as the server takes it: lowercase letters, digits and `-`. */
const ACP_AGENT_ID = /^[a-z0-9][a-z0-9-]{0,63}$/;

/** How the agent picker and an address name an agent: `claude`, `codex`, or `acp:<id>`. */
export function agentKey(agent: SessionAgent): string {
  return agent.source === "acp" && agent.acpAgent ? `acp:${agent.acpAgent}` : agent.source;
}

/** The agent `value` names ({@link agentKey}), or `null` when it names none. */
export function parseAgentKey(value: unknown): SessionAgent | null {
  if (typeof value !== "string") return null;
  if (isSessionSource(value)) return { source: value, acpAgent: null };
  const id = value.startsWith("acp:") ? value.slice(4) : null;
  return id !== null && ACP_AGENT_ID.test(id) ? { source: "acp", acpAgent: id } : null;
}

export type NewConversation = {
  text: string;
  model: string;
  effort?: string | null;
  /** Client-only: resolved account UUID used to update the local `/api/models` fallback cache after send; never serialized on the wire. */
  fallbackCacheAccountId?: string | null;
} & (
  | {
      kind: "session"; source: SessionSource; cwd: string; permission: string; accountId?: string | null;
      /** The ACP agent an `acp` session starts on, by id. */
      acpAgent?: string | null;
      /** `"start"`: `accountId` is the one the start rule named (`placed: false`), not a pick. */
      accountFrom?: "start";
      /** Paths `POST /api/uploads` answered, sent with the first message as a later message sends them. */
      images?: string[];
      files?: string[];
    }
  | {
      kind: "chat"; source: ChatSource | "api"; providerReady: boolean;
      /** A CLI chat's login, as for a session: absent follows the default, `null` is the local login. */
      accountId?: string | null;
      /** `"start"`: `accountId` is the one the start rule named (`placed: false`), not a pick. */
      accountFrom?: "start";
      /** Paths `POST /api/uploads` answered, sent with the first message as a session's are. */
      images?: string[];
      files?: string[];
    }
);

export function canCreateConversation(input: NewConversation, busy: boolean): boolean {
  if (busy || !input.text.trim()) return false;
  return input.kind === "session"
    ? !!input.cwd.trim() && (input.source !== "acp" || !!input.acpAgent)
    : input.source !== "api" || (input.providerReady && !!input.model);
}

/**
 * Keep omitted effort/account distinct from an explicit local login.
 *
 * Both CLIs now carry an account: `accountId` absent means "follow this CLI's
 * stored default", `null` means the user asked for the local login by hand.
 *
 * An empty model or permission is left out: an ACP agent may publish neither
 * (or only one of them), and refuses a start that names an unsupported value.
 */
export function creationRequest(input: NewConversation, clientMessageId?: string) {
  const common = { text: input.text.trim(), ...(input.model ? { model: input.model } : {}), ...(input.effort ? { effort: input.effort } : {}) };
  return input.kind === "session"
    ? { path: "/api/sessions/new" as const, body: {
        ...common, source: input.source, cwd: input.cwd.trim(), ...(input.permission ? { permission: input.permission } : {}),
        ...(input.source === "acp" && input.acpAgent ? { acpAgent: input.acpAgent } : {}),
        ...(input.accountId !== undefined ? { accountId: input.accountId } : {}),
        ...(input.accountFrom ? { accountFrom: input.accountFrom } : {}),
        // Omitted when empty, so a start with nothing attached is the body an
        // older server always took.
        ...(input.images?.length ? { images: input.images } : {}),
        ...(input.files?.length ? { files: input.files } : {}),
        ...(clientMessageId ? { clientMessageId } : {}),
      } }
    : { path: "/api/chats/new" as const, body: input.source === "api"
        ? { backend: input.source, ...(input.model ? { model: input.model } : {}) }
        : { ...common, backend: input.source,
            ...(input.accountId !== undefined ? { accountId: input.accountId } : {}),
            ...(input.accountFrom ? { accountFrom: input.accountFrom } : {}),
            // Omitted when empty, so a chat with nothing attached is the body
            // an older server always took. The api backend never reaches here:
            // its body carries no attachment fields at all.
            ...(input.images?.length ? { images: input.images } : {}),
            ...(input.files?.length ? { files: input.files } : {}) } };
}

export interface PendingCreatedSession {
  source: SessionSource;
  id: string;
}

interface SessionRef {
  source: SessionSource;
  id: string;
}

export function resolveCreatedSession(
  pending: PendingCreatedSession | null,
  sessions: readonly SessionRef[] | null,
): PendingCreatedSession | null {
  if (!pending || !sessions) return null;
  return sessions.some((session) => session.source === pending.source && session.id === pending.id)
    ? pending
    : null;
}

/** The id a start attempt goes under, and the request it was minted for. */
export interface CreationAttempt {
  key: string;
  clientMessageId: string;
}

/**
 * The `clientMessageId` for starting this session, reused by every retry of it.
 *
 * A start whose answer was lost is retried by pressing the button again, and
 * the server answers a repeated id with the session it already started rather
 * than a second one. The id only holds while the request is the same request:
 * an edited prompt, directory or setting is a different session, and gets a
 * new one.
 */
export function creationAttempt(
  previous: CreationAttempt | null,
  input: NewConversation,
  mint: () => string,
): CreationAttempt {
  const key = JSON.stringify(creationRequest(input).body);
  return previous?.key === key ? previous : { key, clientMessageId: mint() };
}

/**
 * The composer-prefs document with a just-started session holding `permission`.
 *
 * The server records the same row before it answers the start; putting it in
 * this page's cache as well means the new session's composer shows — and sends
 * — the mode it was started with immediately, instead of the CLI default for as
 * long as a refetch takes. A dangerous mode is included: the new-session screen
 * showed it before the start was sent.
 */
export function withStartedPermission(
  doc: ComposerPrefs | undefined,
  source: SessionSource,
  id: string,
  permission: string,
): ComposerPrefs {
  const key = `${source}/${id}`;
  return {
    defaults: doc?.defaults ?? {},
    sessions: { ...(doc?.sessions ?? {}), [key]: { ...(doc?.sessions[key] ?? {}), permission } },
  };
}

const SENDABLE_MODEL = /^[A-Za-z0-9][\w.:-]*(?:\[[A-Za-z0-9]+\])?$/;

function claudeEffortsFor(model: string): string[] {
  const lower = model.toLowerCase();
  if (lower.includes("haiku") || lower.includes("sonnet-4-5")) return [];
  if (lower.includes("opus-4-5")) return ["low", "medium", "high"];
  if (lower.includes("opus-4-6") || lower.includes("sonnet-4-6")) return ["low", "medium", "high", "max"];
  return ["low", "medium", "high", "xhigh", "max"];
}

/**
 * Promote `model` to index 0 of a cached Claude `fallback` model list using
 * the same rules as the server, so another new session or chat opened within
 * the 5-minute query cache window stays on that model. Non-fallback lists
 * (`cache`, `account_env`) and unsendable model ids are returned untouched.
 */
export function promoteFallbackModelList(list: ModelList | undefined, model: string): ModelList | undefined {
  if (!list || list.source !== "fallback") return list;
  const trimmed = model.trim();
  if (!trimmed || trimmed.length > 100 || !SENDABLE_MODEL.test(trimmed)) return list;
  const idx = list.models.findIndex((entry) => entry.id === trimmed);
  if (idx === 0) return list;
  if (idx > 0) {
    const chosen = list.models[idx]!;
    return {
      ...list,
      models: [chosen, ...list.models.slice(0, idx), ...list.models.slice(idx + 1)],
    };
  }
  const efforts = claudeEffortsFor(trimmed);
  const added: ModelInfo = {
    id: trimmed,
    label: null,
    efforts,
    defaultEffort: efforts.length > 0 ? "medium" : null,
  };
  return {
    ...list,
    models: [added, ...list.models],
  };
}
