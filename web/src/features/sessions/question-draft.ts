/**
 * What a question card has been typed into and ticked so far, kept in the
 * browser.
 *
 * The card's draft is not a composer's: it belongs to one `AskUserQuestion`
 * call, not a session, and the card is unmounted and rebuilt whenever the
 * session is switched away from (the detail is keyed by session), and trimmed
 * out of a window that follows its tail. Held only in React state, as it was,
 * everything typed into "Other" and every tick was gone on the way back.
 *
 * So it is stored here, by the machine, the session and the call's `tool_use`
 * id — the same id the question's record is joined on. An answer through the
 * card, a dismissal, another screen winning the race or the turn stopping all
 * settle the record; the card clears the key the moment it draws a settled
 * question. An `expired` one stays answerable, so its draft stays too.
 *
 * Plain text and tick indexes, and nothing a question's text says: a settled
 * question is never answered again, so a stale key only has to be readable
 * until it is cleared.
 */
import type { MachineKey } from "@/lib/machines/key";
import { type KeyValueStorage, type ListableStorage, machineKeysNamed, machineStorageKey } from "@/lib/machines/storage";
import { EMPTY_DRAFT, type QuestionDraft } from "./session-questions";
import type { DraftStorage } from "./session-draft";

interface StoredQuestionDraft {
  version: 1;
  picked: Record<string, readonly number[]>;
  other: Record<string, string>;
}

/** The draft's name on its machine: one per call, so two cards never meet. */
const draftName = (session: { source: string; id: string }, toolUseId: string) =>
  `question.${session.source}.${session.id}.${toolUseId}`;

/** The storage key of a card's draft: `rh.question.<source>.<id>.<tool use id>` on the local machine. */
export function questionDraftKey(
  machine: MachineKey,
  session: { source: string; id: string },
  toolUseId: string,
): string {
  return machineStorageKey(machine, draftName(session, toolUseId));
}

/** Indexes are question positions: a model may repeat a label, and a tick has to name the button. */
function isIndex(key: string): boolean {
  return /^\d+$/.test(key);
}

function decodeQuestionDraft(raw: string | null): QuestionDraft {
  if (raw === null) return EMPTY_DRAFT;
  try {
    const parsed = JSON.parse(raw) as Partial<StoredQuestionDraft>;
    if (parsed.version !== 1 || !parsed.picked || !parsed.other) return EMPTY_DRAFT;
    const picked: Record<number, readonly number[]> = {};
    for (const [index, ticks] of Object.entries(parsed.picked)) {
      if (!isIndex(index) || !Array.isArray(ticks)) continue;
      if (ticks.every((tick) => Number.isInteger(tick) && tick >= 0)) picked[Number(index)] = ticks;
    }
    const other: Record<number, string> = {};
    for (const [index, text] of Object.entries(parsed.other)) {
      if (isIndex(index) && typeof text === "string") other[Number(index)] = text;
    }
    return { picked, other };
  } catch {
    // A key written by another build, or by hand: an empty draft is still answerable.
    return EMPTY_DRAFT;
  }
}

export function readQuestionDraft(storage: DraftStorage, key: string): QuestionDraft {
  try {
    return decodeQuestionDraft(storage.getItem(key));
  } catch {
    return EMPTY_DRAFT;
  }
}

/** Nothing picked and nothing typed: the key is removed rather than holding an empty draft. */
function isEmpty(draft: QuestionDraft): boolean {
  return (
    Object.values(draft.picked).every((ticks) => ticks.length === 0) &&
    Object.values(draft.other).every((text) => text === "")
  );
}

export function writeQuestionDraft(storage: DraftStorage, key: string, draft: QuestionDraft): void {
  try {
    if (isEmpty(draft)) {
      storage.removeItem(key);
      return;
    }
    const stored: StoredQuestionDraft = {
      version: 1,
      picked: Object.fromEntries(Object.entries(draft.picked).filter(([, ticks]) => ticks.length > 0)),
      other: Object.fromEntries(Object.entries(draft.other).filter(([, text]) => text !== "")),
    };
    storage.setItem(key, JSON.stringify(stored));
  } catch {
    // storage unavailable: the card's in-memory draft still works
  }
}

export function clearQuestionDraft(storage: DraftStorage, key: string): void {
  try {
    storage.removeItem(key);
  } catch {
    // storage unavailable: nothing to clear
  }
}

/*
 * The same draft kept by request rather than by call: a store of its own,
 * with nothing of the call's above in it and no card using it yet.
 *
 * - A key per request: its machine, its session and its request id. The call
 *   asked again is a new request, and starts from nothing of the last one's.
 * - Each write is the whole draft and the time it was written, the last write
 *   winning; an empty draft removes the key.
 * - Read, a key is not there, a draft, or something unreadable — storage
 *   that throws, a value that is not JSON, a version this build does not know
 *   — and unreadable is not empty: there is nothing to restore from it, and
 *   the sweep leaves it where it is.
 * - Once a page, every key of every machine's last written more than
 *   {@link REQUEST_DRAFT_KEPT_MS} ago is swept away.
 *
 * Every step is synchronous, and none listens to anything: no timer, no
 * `storage` event, no channel between tabs.
 */

/**
 * How long a request's draft is kept after it was last written, before the
 * sweep takes it. A product decision, the maintainers', not something the
 * code needs: a week, as long as the device keeps a settled question on
 * record (`KEEP_FOR_MS` in `crates/droppen-provider/src/prompt_store.rs`).
 */
export const REQUEST_DRAFT_KEPT_MS = 7 * 24 * 60 * 60 * 1000;

/**
 * The start of every request's draft's name. Neither it nor the call's
 * (`question.`) starts the other, so a scan for one never meets a key of the
 * other.
 */
const REQUEST_DRAFT = "question-draft/";

/** The storage key of a request's draft: `rh.question-draft/<source>/<id>/<request id>` on the local machine. */
export function requestDraftKey(machine: MachineKey, session: { source: string; id: string }, requestId: string): string {
  // Each part encoded, so a `/` inside one never makes two requests' keys meet.
  const parts = [session.source, session.id, requestId].map(encodeURIComponent);
  return machineStorageKey(machine, `${REQUEST_DRAFT}${parts.join("/")}`);
}

interface StoredRequestDraft {
  version: 1;
  /** `Date.now()` when it was written. */
  writtenAt: number;
  picked: Record<string, readonly number[]>;
  other: Record<string, string>;
}

/** A request's draft as read back from storage. */
export type RequestDraftRead =
  | { state: "none" }
  | { state: "draft"; draft: QuestionDraft; writtenAt: number }
  | { state: "unreadable" };

const NONE: RequestDraftRead = { state: "none" };
const UNREADABLE: RequestDraftRead = { state: "unreadable" };

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function decodeRequestDraft(raw: string): RequestDraftRead {
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    return UNREADABLE;
  }
  if (!isRecord(parsed) || parsed.version !== 1 || !isRecord(parsed.picked) || !isRecord(parsed.other)) return UNREADABLE;
  const { writtenAt } = parsed;
  if (typeof writtenAt !== "number" || !Number.isFinite(writtenAt)) return UNREADABLE;
  // An entry that is not a question's is skipped, as by the call's draft: the rest is still the draft.
  const picked: Record<number, readonly number[]> = {};
  for (const [index, ticks] of Object.entries(parsed.picked)) {
    if (!isIndex(index) || !Array.isArray(ticks)) continue;
    if (ticks.every((tick) => Number.isInteger(tick) && tick >= 0)) picked[Number(index)] = ticks;
  }
  const other: Record<number, string> = {};
  for (const [index, text] of Object.entries(parsed.other)) {
    if (isIndex(index) && typeof text === "string") other[Number(index)] = text;
  }
  return { state: "draft", draft: { picked, other }, writtenAt };
}

export function readRequestDraft(storage: KeyValueStorage, key: string): RequestDraftRead {
  let raw: string | null;
  try {
    raw = storage.getItem(key);
  } catch {
    return UNREADABLE;
  }
  return raw === null ? NONE : decodeRequestDraft(raw);
}

/** Write the whole of `draft`, written at `now`; an empty one removes the key. */
export function writeRequestDraft(storage: KeyValueStorage, key: string, draft: QuestionDraft, now: number): void {
  try {
    if (isEmpty(draft)) {
      storage.removeItem(key);
      return;
    }
    const stored: StoredRequestDraft = {
      version: 1,
      writtenAt: now,
      picked: Object.fromEntries(Object.entries(draft.picked).filter(([, ticks]) => ticks.length > 0)),
      other: Object.fromEntries(Object.entries(draft.other).filter(([, text]) => text !== "")),
    };
    storage.setItem(key, JSON.stringify(stored));
  } catch {
    // storage unavailable or full: the card's in-memory draft still works
  }
}

/** Remove one request's draft, whatever it holds. */
export function removeRequestDraft(storage: KeyValueStorage, key: string): void {
  try {
    storage.removeItem(key);
  } catch {
    // storage unavailable: nothing to remove
  }
}

/**
 * Remove every request's draft, on every machine, last written more than
 * {@link REQUEST_DRAFT_KEPT_MS} before `now`. One that cannot be read is
 * left as it is.
 */
export function sweepRequestDrafts(storage: ListableStorage | null, now: number): void {
  if (!storage) return;
  let keys: string[];
  try {
    keys = machineKeysNamed(storage, REQUEST_DRAFT);
  } catch {
    // storage unavailable: nothing to sweep
    return;
  }
  for (const key of keys) {
    const read = readRequestDraft(storage, key);
    if (read.state === "draft" && now - read.writtenAt > REQUEST_DRAFT_KEPT_MS) removeRequestDraft(storage, key);
  }
}
