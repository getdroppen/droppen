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
 * question. An `expired` one stays answerable, so its draft stays too. A draft
 * names the request it was made for: the same call asked again (a new request)
 * starts empty, not with what was ticked for the last one.
 *
 * And each request's draft is kept apart, under the call's key and its own
 * request id (`slotOf`). With one key for the call, a pane still drawing the
 * old request, typing on, wrote over what another pane had typed for the new
 * one. The call's own key is still read: a draft stored there before requests
 * had their own, or made before its request was known, and moved into its
 * request's when that is written.
 *
 * Plain text and tick indexes, and nothing a question's text says: a settled
 * question is never answered again, so a stale key only has to be readable
 * until it is cleared.
 *
 * Not while an answer from it may still be taken back, though. The device
 * marks an expired question's answer taken before it sends the message, and
 * takes it back if the send fails: a page that sees the question answered
 * then may be seeing that moment. The page that sent the answer knows (its
 * decision has had no reply of its own); another page of the same browser,
 * or the same page loaded again, does not, and would clear the draft they
 * share. So a sent answer is noted beside its draft (`noteAnswerSent`) until
 * its reply comes (`noteAnswerReplied`), and a settled card keeps a draft
 * whose answer went out less than [`SENT_KEPT_MS`] ago (`answerKeptFor`).
 * A page that saw the question given back may write the draft again in that
 * time: the note is stamped again with it, as new work kept as long again.
 * And a page's settled card may be old by then. So, run out, the note clears
 * the draft only once the device lists the question settled and nothing has
 * stamped the note since (`answerNoted`).
 */
import type { MachineKey } from "@/lib/machines/key";
import { machineStorageKey } from "@/lib/machines/storage";
import { EMPTY_DRAFT, type QuestionDraft } from "./session-questions";
import type { DraftStorage } from "./session-draft";

interface StoredQuestionDraft {
  version: 1;
  /** The request it was made for; absent from a draft stored before drafts named one. */
  requestId?: string;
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

/** Where `requestId`'s draft is kept under the call's key `key`. */
const slotOf = (key: string, requestId: string) => `${key}#${requestId}`;

/** Where it is noted that an answer to `requestId` went out from the draft under `key`, and when. */
const sentOf = (key: string, requestId: string) => `${slotOf(key, requestId)}!sent`;

/**
 * How long a sent answer with no reply keeps its draft from a card that draws
 * the question settled. The device takes an answer back only while that
 * answer's own request is being handled, and a card gives the request up
 * after twenty seconds; ten minutes is far past both.
 */
export const SENT_KEPT_MS = 10 * 60_000;

/** [`SENT_KEPT_MS`], which a test sets shorter to see it run out. */
export const sentTiming = { keptMs: SENT_KEPT_MS };

/** An answer to `requestId` went out from the draft under `key` (at `now`), and has had no reply yet. */
export function noteAnswerSent(storage: DraftStorage, key: string, requestId: string, now = Date.now()): void {
  try {
    storage.setItem(sentOf(key, requestId), String(now));
  } catch {
    // storage unavailable or full: only this page knows the answer is out
  }
}

/** The answer to `requestId` had its reply: nothing of it can be taken back now. */
export function noteAnswerReplied(storage: DraftStorage, key: string, requestId: string): void {
  try {
    storage.removeItem(sentOf(key, requestId));
  } catch {
    // storage unavailable: nothing was noted
  }
}

/**
 * The note that an answer to `requestId` went out from the draft under `key`,
 * as stored: it changes with every write of the draft since. `null` when
 * there is none, or storage cannot be read.
 */
export function answerNoted(storage: DraftStorage, key: string, requestId: string): string | null {
  try {
    return storage.getItem(sentOf(key, requestId));
  } catch {
    return null;
  }
}

/**
 * How much longer, from `now`, an answer to `requestId` sent from the draft
 * under `key` with no reply yet keeps that draft: what is left of
 * [`SENT_KEPT_MS`] since it went out, and 0 when nothing of it is left or
 * nothing went out.
 */
export function answerKeptFor(storage: DraftStorage, key: string, requestId: string, now = Date.now()): number {
  try {
    const at = Number(storage.getItem(sentOf(key, requestId)) ?? Number.NaN);
    if (!Number.isFinite(at)) return 0;
    return Math.max(0, Math.min(sentTiming.keptMs, sentTiming.keptMs - (now - at)));
  } catch {
    return 0;
  }
}

/** Indexes are question positions: a model may repeat a label, and a tick has to name the button. */
function isIndex(key: string): boolean {
  return /^\d+$/.test(key);
}

function decodeQuestionDraft(raw: string | null, requestId: string | undefined): QuestionDraft {
  if (raw === null) return EMPTY_DRAFT;
  try {
    const parsed = JSON.parse(raw) as Partial<StoredQuestionDraft>;
    if (parsed.version !== 1 || !parsed.picked || !parsed.other) return EMPTY_DRAFT;
    if (requestId !== undefined && typeof parsed.requestId === "string" && parsed.requestId !== requestId) return EMPTY_DRAFT;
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

/** `requestId`'s draft under the call's key `key`: its own, else the call's key's if that was made for it (or names none). */
export function readQuestionDraft(storage: DraftStorage, key: string, requestId?: string): QuestionDraft {
  try {
    const own = requestId === undefined ? null : storage.getItem(slotOf(key, requestId));
    return decodeQuestionDraft(own ?? storage.getItem(key), requestId);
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

/**
 * Whether the draft at `key` is `requestId`'s to remove: it names that request,
 * or none (stored before drafts named one, and read as any request's). With
 * no `requestId`, whatever is there. One that cannot be read is nobody's to
 * remove: it may be the only copy of another request's.
 */
function ownDraft(storage: DraftStorage, key: string, requestId: string | undefined): boolean {
  if (requestId === undefined) return true;
  try {
    const named = (JSON.parse(storage.getItem(key) ?? "null") as Partial<StoredQuestionDraft> | null)?.requestId;
    return typeof named !== "string" || named === requestId;
  } catch {
    return false;
  }
}

/**
 * Keep `draft` for `requestId`, in its own place; emptied, it is removed. What
 * the call's key holds for it (`ownDraft`) is moved there, and no other
 * request's draft is touched. Moved once the new place is written: a write
 * that fails (storage full) leaves the call's key as it was, to be read back.
 * A note that an answer from it went out is stamped again (`answerNoted`).
 */
export function writeQuestionDraft(storage: DraftStorage, key: string, draft: QuestionDraft, requestId?: string): void {
  const at = requestId === undefined ? key : slotOf(key, requestId);
  try {
    if (isEmpty(draft)) {
      storage.removeItem(at);
    } else {
      const stored: StoredQuestionDraft = {
        version: 1,
        ...(requestId !== undefined ? { requestId } : {}),
        picked: Object.fromEntries(Object.entries(draft.picked).filter(([, ticks]) => ticks.length > 0)),
        other: Object.fromEntries(Object.entries(draft.other).filter(([, text]) => text !== "")),
      };
      storage.setItem(at, JSON.stringify(stored));
    }
    if (requestId !== undefined && ownDraft(storage, key, requestId)) storage.removeItem(key);
    if (requestId !== undefined && storage.getItem(sentOf(key, requestId)) !== null) noteAnswerSent(storage, key, requestId);
  } catch {
    // storage unavailable or full: what it holds stays, and the card's in-memory draft still works
  }
}

/**
 * `requestId` is settled: its draft goes. Another request's draft under the
 * same call (the call asked again) stays: a settled card drawn for the old
 * request must not take the new one's with it.
 */
export function clearQuestionDraft(storage: DraftStorage, key: string, requestId?: string): void {
  try {
    if (requestId !== undefined) {
      storage.removeItem(slotOf(key, requestId));
      storage.removeItem(sentOf(key, requestId));
    }
    if (ownDraft(storage, key, requestId)) storage.removeItem(key);
  } catch {
    // storage unavailable: nothing to clear
  }
}
