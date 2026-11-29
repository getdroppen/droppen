/*
 * Structured user-role messages delivered into a session via API or the local
 * agent bus:
 *
 * 1. `<decision …>…</decision>` — dont-do owner decision receipts (standalone
 *    or wrapped inside `<cross-session-message …>`).
 * 2. `<cross-session-message … kind="status" …>` — #743 automatic status
 *    receipts from Droppen.
 * 3. `<cross-session-message …>` — peer cross-session messages and
 *    `start_session` initial prompt envelopes.
 *
 * Parsing is display-only: the underlying text delivered to the agent is never
 * altered, and every parsed shape retains `raw` for the "view raw" toggle.
 */

const XML_ENTITIES: Record<string, string> = {
  "&quot;": '"',
  "&apos;": "'",
  "&lt;": "<",
  "&gt;": ">",
  "&amp;": "&",
};

/** Unescape basic XML entities once without double-decoding. */
export function unescapeXml(raw: string): string {
  return raw.replace(/&(?:quot|apos|lt|gt|amp);/g, (entity) => XML_ENTITIES[entity] ?? entity);
}

/** Parse XML attributes from an opening tag's attribute substring. */
function parseAttrs(raw: string): Record<string, string> {
  const attrs: Record<string, string> = {};
  const re = /\b([a-zA-Z_][\w:-]*)\s*=\s*(?:"([^"]*)"|'([^']*)')/g;
  let match: RegExpExecArray | null;
  while ((match = re.exec(raw)) !== null) {
    const key = match[1]!;
    const value = match[2] ?? match[3] ?? "";
    attrs[key] = unescapeXml(value);
  }
  return attrs;
}

/** Validate a URL for safe clickable external links (`http:` / `https:` only). */
export function safeHttpUrl(raw: string | null | undefined): string | null {
  if (!raw) return null;
  const trimmed = raw.trim();
  if (!trimmed) return null;
  try {
    const parsed = new URL(trimmed);
    if (parsed.protocol === "http:" || parsed.protocol === "https:") {
      return parsed.href;
    }
    return null;
  } catch {
    return null;
  }
}

/** Outer `<cross-session-message …>…</cross-session-message>` metadata. */
export interface CrossSessionEnvelope {
  kind: "cross_session";
  /** Sender display name (`from-name`), if provided. */
  fromName: string | null;
  /** Canonical sender ref (`from`), e.g. `claude/<id>` or `acp/<id>`. */
  fromRef: string | null;
  /** Cross-session hop count (`hop`), if present. */
  hop: string | null;
  /** Creator ref (`created-by`) on `start_session` initial prompts. */
  createdBy: string | null;
  /** Reporting target (`report-to`) on `start_session` initial prompts. */
  reportTo: string | null;
  /** Permission mode (`permission`) stamped on `start_session` initial prompts. */
  permission: string | null;
  /** Envelope `kind` attribute (e.g. `status`), if present. */
  envelopeKind: string | null;
  /** Inner message body with outer envelope tags stripped. */
  body: string;
  /** All parsed opening-tag attributes. */
  attrs: Record<string, string>;
  /** Exact raw text as stored in the transcript. */
  raw: string;
}

/** Structured `<decision …>…</decision>` receipt from dont-do. */
export interface DecisionReceipt {
  kind: "decision";
  /** Decision UUID (`id` attribute), if present. */
  id: string | null;
  /** Issue key (`issue` attribute or `<issue>` tag), e.g. `DD-473`. */
  issue: string | null;
  /** Who answered (`answered_by`), if present. */
  answeredBy: string | null;
  /** ISO-8601 answer timestamp (`answered_at`), if present. */
  answeredAt: string | null;
  /** Question / prompt title (preserves line breaks). */
  question: string | null;
  /** Selected option label(s) from `<choice>` / `<option>` / `<selected>`. */
  choices: string[];
  /** Custom reply written by the owner (preserves line breaks). */
  reply: string | null;
  /** Associated worker or PR reference (`<worker_or_pr>` / `<worker>` / `<pr>`). */
  workerOrPr: string | null;
  /** Safe clickable `http:` / `https:` URL from `<link>` / `<url>`. */
  link: string | null;
  /** Raw link string when `<link>` was present even if non-HTTP. */
  rawLink: string | null;
  /** Outer cross-session envelope if delivered wrapped in one, else `null`. */
  envelope: CrossSessionEnvelope | null;
  /** Exact raw text as stored in the transcript. */
  raw: string;
}

/** #743 automatic status receipt (`<cross-session-message from="droppen" kind="status" …>`). */
export interface StatusReceipt {
  kind: "status";
  /** Sender display name (`from-name`, typically `Droppen`). */
  fromName: string | null;
  /** Event type: `turn_end`, `error`, `exit`, `waiting`, `loop_limit`, etc. */
  event: string;
  /** Watched session ref (`subject`), e.g. `claude/w1`. */
  subject: string | null;
  /** Watched session name (`subject-name`), e.g. `@worker-a`. */
  subjectName: string | null;
  /** Reported status (`idle`, `error`, `waiting`, etc.). */
  status: string | null;
  /** Error classification (`usage_limit`, `rate_limit`, `auth`, etc.). */
  error: string | null;
  /** State start timestamp (`since`). */
  since: string | null;
  /** Delivery timestamp (`sent`). */
  sent: string | null;
  /** Automation depth (`depth`). */
  depth: string | null;
  /** Hold info (`held` attribute), when delayed for child sessions. */
  held: string | null;
  /** First-line summary (with leading `[status] ` trimmed). */
  headline: string;
  /** Optional secondary detail line (`error: …`, `waiting on: …`, etc.). */
  detail: string | null;
  /** Optional `last message: …` excerpt (omitting `(none)`). */
  lastMessage: string | null;
  /** Optional `waiting for: …` duration text. */
  waitingFor: string | null;
  /** Exact raw text as stored in the transcript. */
  raw: string;
}

export type StructuredUserMessage = DecisionReceipt | StatusReceipt | CrossSessionEnvelope;

const CROSS_OPEN = /^\s*<cross-session-message\b([^>]*)>\s*/;
const CROSS_CLOSE = /\s*<\/cross-session-message>\s*$/;

const DECISION_OPEN = /^\s*<decision\b([^>]*)>\s*/i;
const DECISION_CLOSE = /\s*<\/decision>\s*$/i;

function nonEmpty(value: string | undefined | null): string | null {
  if (value === undefined || value === null) return null;
  const trimmed = value.trim();
  return trimmed ? trimmed : null;
}

/**
 * Trim only leading/trailing blank lines while preserving internal newlines
 * and indentation inside multi-line text blocks (like owner replies).
 */
function trimOuterBlankLines(raw: string): string | null {
  const normalized = raw.replace(/\r\n/g, "\n").replace(/^\n+|\n+$/g, "");
  if (!normalized.trim()) return null;
  return normalized.trim();
}

function extractTagValues(inner: string, tagNames: readonly string[]): string[] {
  const out: string[] = [];
  const pattern = tagNames.join("|");
  const re = new RegExp(`<(${pattern})\\b[^>]*>([\\s\\S]*?)<\\/\\1>`, "gi");
  let match: RegExpExecArray | null;
  while ((match = re.exec(inner)) !== null) {
    const cleaned = trimOuterBlankLines(unescapeXml(match[2] ?? ""));
    if (cleaned !== null) out.push(cleaned);
  }
  return out;
}

function extractFirstTag(inner: string, tagNames: readonly string[]): string | null {
  return extractTagValues(inner, tagNames)[0] ?? null;
}

/** Parse a `<cross-session-message …>` envelope with full attributes. */
export function parseCrossSessionEnvelope(text: string): CrossSessionEnvelope | null {
  const open = CROSS_OPEN.exec(text);
  if (!open) return null;
  const attrs = parseAttrs(open[1] ?? "");
  const body = text.slice(open[0].length).replace(CROSS_CLOSE, "").trim();
  return {
    kind: "cross_session",
    fromName: nonEmpty(attrs["from-name"]),
    fromRef: nonEmpty(attrs.from),
    hop: nonEmpty(attrs.hop),
    createdBy: nonEmpty(attrs["created-by"]),
    reportTo: nonEmpty(attrs["report-to"]),
    permission: nonEmpty(attrs.permission),
    envelopeKind: nonEmpty(attrs.kind),
    body,
    attrs,
    raw: text,
  };
}

/** Parse a `<decision …>…</decision>` block (standalone or inside an envelope). */
export function parseDecisionReceipt(
  text: string,
  envelope: CrossSessionEnvelope | null = null,
  rawOverride?: string,
): DecisionReceipt | null {
  const open = DECISION_OPEN.exec(text);
  if (!open || !DECISION_CLOSE.test(text)) return null;
  const attrs = parseAttrs(open[1] ?? "");
  const inner = text.slice(open[0].length).replace(DECISION_CLOSE, "");

  const issue = nonEmpty(attrs.issue) ?? extractFirstTag(inner, ["issue"]);
  const id = nonEmpty(attrs.id);
  const answeredBy = nonEmpty(attrs.answered_by ?? attrs["answered-by"]) ?? extractFirstTag(inner, ["answered_by", "answered-by"]);
  const answeredAt = nonEmpty(attrs.answered_at ?? attrs["answered-at"]) ?? extractFirstTag(inner, ["answered_at", "answered-at"]);
  const question = extractFirstTag(inner, ["question", "title", "prompt"]);
  const choices = extractTagValues(inner, ["choice", "option", "selected"]);
  const reply = extractFirstTag(inner, ["reply", "custom_reply", "custom-reply", "response", "comment", "note", "answer"]);
  const workerOrPr = extractFirstTag(inner, ["worker_or_pr", "worker-or-pr", "worker", "pr"]);
  const rawLink = extractFirstTag(inner, ["link", "url"]);
  const link = safeHttpUrl(rawLink);

  // Require at least one recognizable decision field so malformed snippets stay plain text.
  if (!issue && !question && choices.length === 0 && !reply && !link) {
    return null;
  }

  return {
    kind: "decision",
    id,
    issue,
    answeredBy,
    answeredAt,
    question,
    choices,
    reply,
    workerOrPr,
    link,
    rawLink,
    envelope,
    raw: rawOverride ?? text,
  };
}

/** Parse a `#743` status receipt out of a `<cross-session-message kind="status">` envelope. */
export function parseStatusReceipt(envelope: CrossSessionEnvelope): StatusReceipt | null {
  if (envelope.envelopeKind !== "status") return null;
  const lines = envelope.body
    .replace(/\r\n/g, "\n")
    .split("\n")
    .map((line) => line.trim())
    .filter(Boolean);

  const first = lines[0] ?? "";
  const headline = first.replace(/^\[status\]\s*/i, "").trim() || (envelope.attrs.event ?? "status");

  let detail: string | null = null;
  let lastMessage: string | null = null;
  let waitingFor: string | null = null;

  for (const line of lines.slice(1)) {
    if (line.startsWith("An automatic receipt from Droppen")) continue;
    const lastMatch = /^last message:\s*(.+)$/i.exec(line);
    if (lastMatch) {
      const value = lastMatch[1]!.trim();
      if (value && value !== "(none)") lastMessage = value;
      continue;
    }
    const waitMatch = /^waiting for:\s*(.+)$/i.exec(line);
    if (waitMatch) {
      waitingFor = waitMatch[1]!.trim();
      continue;
    }
    if (!detail) {
      detail = line;
    }
  }

  return {
    kind: "status",
    fromName: envelope.fromName,
    event: nonEmpty(envelope.attrs.event) ?? "status",
    subject: nonEmpty(envelope.attrs.subject),
    subjectName: nonEmpty(envelope.attrs["subject-name"]),
    status: nonEmpty(envelope.attrs.status),
    error: nonEmpty(envelope.attrs.error),
    since: nonEmpty(envelope.attrs.since),
    sent: nonEmpty(envelope.attrs.sent),
    depth: nonEmpty(envelope.attrs.depth),
    held: nonEmpty(envelope.attrs.held),
    headline,
    detail,
    lastMessage,
    waitingFor,
    raw: envelope.raw,
  };
}

/**
 * Classify a user-role transcript text into a structured message card, or
 * return `null` for ordinary messages typed by the user.
 */
export function structuredUserMessageOf(text: string): StructuredUserMessage | null {
  const envelope = parseCrossSessionEnvelope(text);
  if (envelope) {
    const status = parseStatusReceipt(envelope);
    if (status) return status;
    const nestedDecision = parseDecisionReceipt(envelope.body, envelope, text);
    if (nestedDecision) return nestedDecision;
    return envelope;
  }
  return parseDecisionReceipt(text, null, text);
}

/**
 * Sender label to display in place of `"USER"` for a structured message:
 * uses `from-name` from the envelope when present, else `from` ref, else the
 * localized `"external delivery"` fallback.
 */
export function structuredSenderLabel(message: StructuredUserMessage, externalDeliveryLabel: string): string {
  if (message.kind === "status") {
    return message.fromName ?? "Droppen";
  }
  if (message.kind === "decision") {
    return message.envelope?.fromName ?? message.envelope?.fromRef ?? externalDeliveryLabel;
  }
  return message.fromName ?? message.fromRef ?? externalDeliveryLabel;
}
