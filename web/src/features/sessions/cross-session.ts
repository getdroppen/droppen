/*
 * The two kinds of user-role text Droppen itself puts in a transcript.
 *
 * Both arrive looking like something the person typed — one as a `[Droppen]`
 * sentence, the other inside a `<cross-session-message …>` envelope — and both
 * read wrong under a USER head with the envelope on show.
 */

/** A message another session sent this one, taken out of its envelope. */
export interface CrossSessionMessage {
  /** The sending session's name, when the envelope named one. */
  from: string | null;
  /**
   * Who sent it, as the envelope's `from` says: `<source>/<id>` for a session
   * on this device's agent bus, `droppen` for Droppen's own receipt, and
   * another sender's own form (`uds:…`) as written.
   */
  ref: string | null;
  /** The sending session's own text. */
  body: string;
  /** Droppen's status receipt, when that is what the message is. */
  status: StatusReceipt | null;
  /**
   * The session a receipt of Droppen's is about, as its envelope names it
   * (`subject`, `subject-name`); `null` for every other message.
   */
  subject: { ref: string; name: string | null } | null;
}

/** A session on this device, as an agent-bus ref names it. */
export interface SessionTarget {
  source: "claude" | "codex" | "acp";
  id: string;
}

const SESSION_REF = /^(claude|codex|acp)\/([^\s/]+)$/;
const UUID_REF = /^([^/]+\/)([0-9a-f]{8})-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

/**
 * The session `ref` names (`claude/<id>`, `codex/<id>`, `acp/<id>`), or `null`
 * for anything else: Droppen itself, another sender's own form, nothing.
 */
export function sessionTargetOf(ref: string | null | undefined): SessionTarget | null {
  const match = ref ? SESSION_REF.exec(ref) : null;
  return match ? { source: match[1] as SessionTarget["source"], id: match[2]! } : null;
}

/**
 * Short display form of a sender ref when no session title or `from-name` is
 * available: trims a UUID suffix (`claude/32bdf2d4-…`) down to its first eight
 * hex digits (`claude/32bdf2d4`), leaving short or custom refs intact.
 */
export function shortSessionRef(ref: string): string {
  const trimmed = ref.trim();
  const match = UUID_REF.exec(trimmed);
  return match ? `${match[1]}${match[2]}` : trimmed;
}

/**
 * A status receipt: Droppen telling this session how another one stopped,
 * read from its `<status-receipt>` body (`agents/status.rs`, `Notice::render`).
 * Every value is as the receipt wrote it, unescaped; event, status and kinds
 * are identifiers, shown as they are.
 */
export interface StatusReceipt {
  /** `turn_end`, `error`, `exit`, `waiting` or `loop_limit`. */
  event: string;
  /** `idle`, `error`, `exited`, `waiting_permission`, `waiting_question` or `loop_limit`. */
  status: string;
  /** The session it is about: its ref, and its name when it has one. */
  session: { ref: string; name: string | null };
  /** How long it has been in that state, as `5m`. */
  for: string | null;
  /** Background tasks it was still minding. */
  background: number | null;
  /** Why a `turn_end` was held: the hold limit, with how long and how many still worked, or a restart. */
  held: { reason: string; for: string | null; busyChildren: number | null } | null;
  /** What a waiting session is asked. */
  waiting: { kind: string; requestId: string | null; text: string } | null;
  /** The error it stopped on: its kind, and its text when there is one. */
  error: { kind: string; text: string | null } | null;
  /** What the account rotation decided. */
  note: string | null;
  /** A loop limit's cap and the event it held back. */
  loopLimit: { maxDepth: number | null; heldBack: string } | null;
  /** The first line of what the session last said, and whether it was cut. */
  lastLine: { text: string; truncated: boolean } | null;
}

const OPEN = /^<cross-session-message\b([^>]*)>\s*/;
const CLOSE = /<\/cross-session-message>\s*$/;

const XML_ENTITIES: Record<string, string> = {
  "&quot;": '"',
  "&apos;": "'",
  "&lt;": "<",
  "&gt;": ">",
  "&amp;": "&",
};

function unescapeXmlEntities(raw: string): string {
  return raw.replace(/&(?:quot|apos|lt|gt|amp);/g, (entity) => XML_ENTITIES[entity] ?? entity);
}

/**
 * `text` as a cross-session message, or `null` for every other text.
 *
 * The envelope is not Droppen's own — it is written by whatever session is
 * sending — so this reads the attributes it needs by name and keeps the body
 * whole rather than depending on their order or on the rest being present.
 */
export function crossSessionOf(text: string): CrossSessionMessage | null {
  const open = OPEN.exec(text);
  if (!open) return null;
  const attrs = open[1] ?? "";
  const rawName = /\bfrom-name="([^"]*)"/.exec(attrs)?.[1];
  const name = rawName ? unescapeXmlEntities(rawName).trim() : "";
  const body = text.slice(open[0].length).replace(CLOSE, "").trim();
  const fromDroppen = receiptEventOf(text) !== null;
  const subject = fromDroppen ? attrOf(attrs, "subject") : null;
  return {
    from: name ? name : null,
    ref: attrOf(attrs, "from"),
    body,
    status: fromDroppen ? statusReceiptOf(body) : null,
    subject: subject ? { ref: subject, name: attrOf(attrs, "subject-name") } : null,
  };
}

/**
 * The event of Droppen's status receipt — `from="droppen" kind="status"` —
 * that `text` is, or `null` for any other text. Every receipt counts, those an
 * older server wrote in prose included: whatever its body, Droppen said it.
 */
export function receiptEventOf(text: string): string | null {
  const attrs = OPEN.exec(text)?.[1];
  if (attrs === undefined || attrOf(attrs, "from") !== "droppen" || attrOf(attrs, "kind") !== "status") return null;
  return attrOf(attrs, "event") ?? "";
}

/** The value of attribute `name` in `attrs`, unescaped, or `null`. */
function attrOf(attrs: string, name: string): string | null {
  const raw = new RegExp(`(?:^|\\s)${name}="([^"]*)"`).exec(attrs)?.[1];
  return raw === undefined ? null : unescapeXmlEntities(raw);
}

/** The attributes of the first `<tag …>` in `body`, or `null`. */
function elementAttrs(body: string, tag: string): string | null {
  return new RegExp(`<${tag}((?:\\s+[\\w-]+="[^"]*")*)\\s*/?>`).exec(body)?.[1] ?? null;
}

/** The text of the first `<tag …>text</tag>` in `body`, unescaped, or `null`. */
function elementText(body: string, tag: string): string | null {
  const raw = new RegExp(`<${tag}(?:\\s+[\\w-]+="[^"]*")*\\s*>([^<]*)</${tag}>`).exec(body)?.[1];
  return raw === undefined ? null : unescapeXmlEntities(raw);
}

function numberOf(raw: string | null): number | null {
  if (raw === null || !/^\d+$/.test(raw)) return null;
  return Number(raw);
}

/**
 * A receipt's `<status-receipt>` body, or `null` for anything else — a
 * receipt an older server wrote in prose among them, which is shown as text,
 * and a text holding more than one receipt, which one line could not show.
 * Each value is read by its element and attribute names, never by position.
 */
export function statusReceiptOf(body: string): StatusReceipt | null {
  const trimmed = body.trim();
  if (!trimmed.startsWith("<status-receipt>") || !trimmed.endsWith("</status-receipt>")) return null;
  // Text a session wrote is escaped, so a real tag here is a second message.
  if (trimmed.split("<status-receipt>").length > 2 || /<\/?cross-session-message\b/.test(trimmed)) return null;
  const session = elementAttrs(trimmed, "session");
  const state = elementAttrs(trimmed, "state");
  const ref = session === null ? null : attrOf(session, "ref");
  const event = state === null ? null : attrOf(state, "event");
  const status = state === null ? null : attrOf(state, "status");
  if (session === null || state === null || ref === null || event === null || status === null) return null;
  const held = elementAttrs(trimmed, "held");
  const waiting = elementAttrs(trimmed, "waiting-on");
  const error = elementAttrs(trimmed, "error");
  const loop = elementAttrs(trimmed, "loop-limit");
  const last = elementAttrs(trimmed, "last-line");
  return {
    event,
    status,
    session: { ref, name: attrOf(session, "name") },
    for: attrOf(state, "for"),
    background: numberOf(attrOf(state, "background")),
    held:
      held === null
        ? null
        : { reason: attrOf(held, "reason") ?? "", for: attrOf(held, "for"), busyChildren: numberOf(attrOf(held, "busy-children")) },
    waiting:
      waiting === null
        ? null
        : { kind: attrOf(waiting, "kind") ?? "", requestId: attrOf(waiting, "request-id"), text: elementText(trimmed, "waiting-on") ?? "" },
    error: error === null ? null : { kind: attrOf(error, "kind") ?? "", text: elementText(trimmed, "error") },
    note: elementText(trimmed, "note"),
    loopLimit:
      loop === null ? null : { maxDepth: numberOf(attrOf(loop, "max-depth")), heldBack: attrOf(loop, "held-back") ?? "" },
    lastLine:
      last === null
        ? null
        : { text: elementText(trimmed, "last-line") ?? "", truncated: attrOf(last, "truncated") === "true" },
  };
}

/** What a receipt line says, in reading order, with the translator it is said in. */
export function statusReceiptFacts(
  receipt: StatusReceipt,
  t: (key: string, values?: Record<string, string | number>) => string,
): string[] {
  const facts = [receipt.session.name ?? receipt.session.ref, receipt.status];
  if (receipt.for) facts.push(receipt.for);
  if (receipt.held) {
    facts.push(
      receipt.held.reason === "restored"
        ? t("held since before a restart")
        : t("held {{duration}} · {{count}} still at work", { duration: receipt.held.for ?? "", count: receipt.held.busyChildren ?? 0 }),
    );
  }
  if (receipt.waiting) facts.push(`${receipt.waiting.kind}: ${receipt.waiting.text}`);
  if (receipt.error) facts.push(receipt.error.text ? `${receipt.error.kind}: ${receipt.error.text}` : receipt.error.kind);
  if (receipt.note) facts.push(receipt.note);
  if (receipt.loopLimit) {
    facts.push(t("loop limit {{depth}} · held back: {{event}}", { depth: receipt.loopLimit.maxDepth ?? "", event: receipt.loopLimit.heldBack }));
  }
  if (receipt.background) facts.push(receipt.background === 1 ? t("1 background task") : t("{{n}} background tasks", { n: receipt.background }));
  return facts;
}

/** The marker Droppen prefixes its own notices with. */
const NOTICE = /^\[Droppen\]\s+/;

/**
 * The sentence of a notice Droppen wrote into the session in its own name
 * (an account rotation, a recovered quota), or `null`.
 */
export function droppenNoticeOf(text: string): string | null {
  const match = NOTICE.exec(text);
  if (!match) return null;
  return text.slice(match[0].length);
}

/**
 * The kind of user-role text `text` carries, in the canonical classification
 * order shared by the transcript (`transcript-rows.tsx`) and the server queue
 * (`server-queue.tsx`).
 */
export type UserTextKind =
  | { kind: "notice"; text: string }
  | { kind: "status_receipt"; receipt: StatusReceipt; subject: { ref: string; name: string | null } | null }
  | { kind: "prose_receipt"; event: string; body: string }
  | { kind: "peer"; message: CrossSessionMessage }
  | { kind: "plain"; text: string };

/**
 * Classify a user-role text once so the transcript and the server queue stay
 * in step: `[Droppen]` notice, structured status receipt, older prose status
 * receipt, cross-session peer message, or ordinary plain text.
 */
export function userTextKind(text: string): UserTextKind {
  const notice = droppenNoticeOf(text);
  if (notice !== null) return { kind: "notice", text: notice };
  const cross = crossSessionOf(text);
  if (!cross) return { kind: "plain", text };
  if (cross.status) return { kind: "status_receipt", receipt: cross.status, subject: cross.subject };
  const event = receiptEventOf(text);
  if (event !== null) return { kind: "prose_receipt", event, body: cross.body };
  return { kind: "peer", message: cross };
}
