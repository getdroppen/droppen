/**
 * The decisions on their way to a device, and what the device said of them,
 * by what they decide: one machine's one session's one request.
 *
 * Not a card's own. A permission or question card is drawn again and again —
 * in two panes at once, unmounted by a session switch and mounted again while
 * its POST is still out — and a lock held by one card (a ref) let the other
 * card, or the same one remounted, send a second, contradicting decision.
 * Here the first press takes the request (`takeDecision`) and every card of
 * that request is busy until it settles; what the device answered is kept
 * for them all (`useDecided`), so each settles at once, not at the next state
 * frame. A failed decision gives the request back, to be made again.
 *
 * And a decision that never answers does not keep it forever: the device is
 * asked what became of the request instead (`sendDecision`), and a decision
 * is never sent again unasked.
 *
 * What the device lists is not the last word, though, whether a look reads it,
 * a `409` names it, or the session's own state brings it. The device marks a
 * decision taken before it delivers it (an expired question's answer before
 * its message is sent, a permission before it is written to the CLI), and
 * takes it back if delivering fails; and a list can leave a request out. So
 * while a decision of this page's has had no answer of its own (still out, or
 * given up on, refused, or beaten by a `409`), a request listed decided may be
 * that moment: it stays in doubt here. A look lets a decision be made again
 * only when it lists the request still open; anything else, and a `409`,
 * keeps the request shut ([`useDecisionUnconfirmed`]) until a look finds it
 * open, or the session's state, having listed it decided, lists it open
 * again: taken back ([`noteRecord`]).
 *
 * A decision the device turned down that a look then finds open is said so
 * by every card of its request ([`useDecisionTurnedDown`]), not only by the
 * card that sent it: that one may be gone by then (a permission's card is
 * drawn only while it is pending).
 */
import { useCallback, useEffect, useSyncExternalStore } from "react";
import type { MachineKey } from "@/lib/machines/key";
import { questionIsOpen, type QuestionState } from "./session-questions";

/** What a decision decides: the request (a permission prompt or a question), on its session, on its machine. */
export interface DecisionTarget {
  machine: MachineKey;
  kind: DecisionKind;
  source: string;
  id: string;
  requestId: string;
}

export type DecisionKind = "permission" | "question";

/** A settled decision learned via `409` after losing a race (or after this page's own earlier attempt went unanswered). */
export interface BeatenDecision<T> {
  record: T;
  /** True when a previous decision from this page on the same request went unanswered (timed out or failed in flight). */
  ownDoubt: boolean;
}

/**
 * How many of the device's answers, and of the requests a decision of this
 * page's is in doubt on, are kept of each kind: enough for every card on
 * screen. A kind's own make room for it, never the other's.
 */
const KEPT = 64;

const flying = new Set<string>();
/** A request a decision of this page's has had no answer of its own on: still out, given up on, or refused. */
interface Doubt {
  /** Shut until known ([`Unconfirmed`]), or `null`: it may be decided again. */
  shut: Unconfirmed | null;
  /** The session's state has listed it decided since: listed open after that, it was taken back. */
  listed: boolean;
  /** Counts what the session's state said of it since ([`noteRecord`]): a look sent before is older than that. */
  moved: number;
  /** Turned down, and found open ([`DecisionRefusedOpen`]): until the next decision or look on it, or the session's state lists it decided. */
  turnedDown?: boolean;
  /** True once a decision from this page on this request went unanswered (timed out or threw before a refusal), so a later 409 may be this page's own attempt. */
  unanswered?: boolean;
  /** Settled record returned by a `409` refusal, promoted to a beaten notice once the session state confirms it settled. */
  beaten?: BeatenDecision<unknown>;
}
const doubts = new Map<string, Doubt>();
const decided = new Map<string, unknown>();
const beaten = new Map<string, BeatenDecision<unknown>>();
const EMPTY_BEATEN: readonly { requestId: string; record: unknown; ownDoubt: boolean }[] = [];
const beatenSessionCache = new Map<string, readonly { requestId: string; record: unknown; ownDoubt: boolean }[]>();
const listeners = new Set<() => void>();
const changed = () => {
  beatenSessionCache.clear();
  for (const listener of [...listeners]) listener();
};
const subscribe = (listener: () => void) => {
  listeners.add(listener);
  return () => void listeners.delete(listener);
};

const keyOf = (target: DecisionTarget) => `${target.kind}\n${target.machine}\n${target.source}/${target.id}\n${target.requestId}`;
const kindOf = (key: string) => key.slice(0, key.indexOf("\n"));

/**
 * `map` with `key` set last, the oldest of its kind let go past [`KEPT`] in
 * the order things were set in; only those `spare` says can go.
 */
function keep<T>(map: Map<string, T>, key: string, value: T, spare: (key: string, value: T) => boolean = () => true): void {
  map.delete(key);
  map.set(key, value);
  const kind = kindOf(key);
  let count = 0;
  for (const other of map.keys()) if (kindOf(other) === kind) count++;
  for (const [old, held] of map) {
    if (count <= KEPT) break;
    if (old === key || kindOf(old) !== kind || !spare(old, held)) continue;
    map.delete(old);
    count--;
  }
}

/**
 * A request in doubt that can be let go to make room. Not one a decision is
 * on its way for, nor one shut until known that the session's state has not
 * listed decided: those are what keep a second decision from going with
 * nothing reconciled, and they go only as they settle. The rest needs no
 * look before a decision: it may be decided again already, or the session's
 * state lists it decided and its record stands for it (listed open again
 * after that, it was taken back).
 */
const spareDoubt = (key: string, doubt: Doubt) => !flying.has(key) && (doubt.shut === null || doubt.listed);

/** `doubts` with `key`'s doubt set last: see [`spareDoubt`]. */
const keepDoubt = (key: string, doubt: Doubt) => keep(doubts, key, doubt, spareDoubt);

/**
 * Take `target` for a decision: false when one is already on its way, from
 * any card, or when nobody knows whether the last one went ([`useDecisionUnconfirmed`]).
 * `look` takes it to ask the device that instead. A decision taken is in
 * doubt until it is answered ([`confirmDecision`]).
 */
export function takeDecision(target: DecisionTarget, look = false): boolean {
  const key = keyOf(target);
  if (flying.has(key) || ((doubts.get(key)?.shut ?? null) !== null) !== look) return false;
  flying.add(key);
  if (!look && !doubts.has(key)) keepDoubt(key, { shut: null, listed: false, moved: 0 });
  const doubt = doubts.get(key);
  if (doubt) {
    doubt.turnedDown = false;
    if (!look) {
      doubt.beaten = undefined;
      beaten.delete(key);
    }
  }
  changed();
  return true;
}

/** The decision on `target` has settled, however it went: it can be made again (after a failure). */
export function releaseDecision(target: DecisionTarget): void {
  if (flying.delete(keyOf(target))) changed();
}

/**
 * What the device answered for `target`: the request as it left it, drawn
 * until the session's state lists it decided too ([`noteRecord`]).
 */
function noteDecided(target: DecisionTarget, record: unknown): void {
  keep(decided, keyOf(target), record);
  changed();
}

/** The device answered this page's decision on `target`: it is the last word, and nothing is in doubt. */
export function confirmDecision(target: DecisionTarget, record: unknown): void {
  const key = keyOf(target);
  doubts.delete(key);
  beaten.delete(key);
  noteDecided(target, record);
}

/**
 * A decision refused with the request as another left it (a `409`). That may
 * be another screen's decision, delivered; or one the device has only taken,
 * another screen's or one of this page's that went unanswered, and takes back
 * if delivering it fails. Which, nobody here can tell, so nothing is drawn
 * decided on it: the request is shut as listed decided (`seen`) until the
 * session's state says more ([`noteRecord`]) or a look finds it open
 * ([`lookAgain`]).
 */
export function noteRefused(target: DecisionTarget, settled?: unknown): void {
  const key = keyOf(target);
  const doubt = doubts.get(key) ?? { shut: null, listed: false, moved: 0 };
  if (!doubts.has(key)) keepDoubt(key, doubt);
  let dirty = false;
  if (settled !== undefined) {
    const ownDoubt = Boolean(doubt.unanswered);
    if (!doubt.beaten || doubt.beaten.record !== settled || doubt.beaten.ownDoubt !== ownDoubt) {
      doubt.beaten = { record: settled, ownDoubt };
      dirty = true;
    }
  }
  if (doubt.listed) {
    if (doubt.beaten !== undefined) {
      keep(beaten, key, doubt.beaten);
      dirty = true;
    }
  } else if (doubt.shut !== "seen") {
    doubt.shut = "seen";
    dirty = true;
  }
  if (dirty) changed();
}

/**
 * The session's state lists `target` open or not. Not open, the request as
 * the device answered it has been caught up with, and is not drawn over the
 * state any more; and a decision in doubt on it is listed decided. Open
 * again after that, it was taken back: it can be decided again.
 */
export function noteRecord(target: DecisionTarget, open: boolean): void {
  const key = keyOf(target);
  let told = !open && decided.delete(key);
  const doubt = doubts.get(key);
  if (doubt && !open && !doubt.listed) {
    doubt.listed = true;
    doubt.turnedDown = false;
    doubt.moved++;
    if (doubt.beaten !== undefined) keep(beaten, key, doubt.beaten);
    told = true;
  } else if (doubt && open && doubt.listed) {
    doubt.listed = false;
    doubt.shut = null;
    doubt.beaten = undefined;
    beaten.delete(key);
    doubt.moved++;
    told = true;
  }
  if (told) changed();
}

/** Dismiss a beaten-decision notice for `target`. */
export function dismissBeatenDecision(target: DecisionTarget): void {
  const key = keyOf(target);
  const doubt = doubts.get(key);
  if (doubt) doubt.beaten = undefined;
  if (beaten.delete(key)) changed();
}

/** Clear all beaten-decision notices for a session and kind (e.g. when leaving the session). */
export function clearSessionBeatenDecisions(
  machine: MachineKey,
  kind: DecisionKind,
  session: { source: string; id: string },
): void {
  const prefix = `${kind}\n${machine}\n${session.source}/${session.id}\n`;
  let dirty = false;
  for (const key of [...beaten.keys()]) {
    if (key.startsWith(prefix)) {
      beaten.delete(key);
      dirty = true;
    }
  }
  for (const [key, doubt] of doubts) {
    if (key.startsWith(prefix) && doubt.beaten !== undefined) {
      doubt.beaten = undefined;
      dirty = true;
    }
  }
  if (dirty) changed();
}

/**
 * [`noteRecord`] for every request the session's state lists, open or not:
 * a card is drawn only for some of them (a permission while it is pending, a
 * question while its row is in the window), and one gone from the screen
 * must still hear it listed decided, and taken back.
 */
export function useListedDecisions(
  session: { machine: MachineKey; source: string; id: string },
  permissions: readonly { requestId: string; state: string }[] | null | undefined,
  questions: readonly { requestId: string; state: QuestionState }[] | null | undefined,
): void {
  const { machine, source, id } = session;
  useEffect(() => {
    for (const permission of permissions ?? []) noteRecord({ machine, kind: "permission", source, id, requestId: permission.requestId }, permission.state === "pending");
    for (const question of questions ?? []) noteRecord({ machine, kind: "question", source, id, requestId: question.requestId }, questionIsOpen(question.state));
  }, [machine, source, id, permissions, questions]);
}

/** Whether a decision on `target` is on its way, from this card or any other. */
export function useDecisionInFlight(target: DecisionTarget | null): boolean {
  const key = target ? keyOf(target) : null;
  const read = useCallback(() => key !== null && flying.has(key), [key]);
  return useSyncExternalStore(subscribe, read, read);
}

/** What the device last answered for `target`, from any card's decision; `null` before that. */
export function useDecided<T>(target: DecisionTarget | null): T | null {
  const key = target ? keyOf(target) : null;
  const read = useCallback(() => (key === null ? null : ((decided.get(key) as T | undefined) ?? null)), [key]);
  return useSyncExternalStore(subscribe, read, read);
}

/**
 * Why nobody knows what became of a decision that went unanswered: the device
 * could not be read, or did not list the request (`unknown`); or it listed the
 * request decided, which the session's state has not said yet (`seen`).
 */
export type Unconfirmed = "unknown" | "seen";

/** Whether the device turned down the last decision on `target` and a look found it open (see [`Doubt`]), whichever card sent it. */
export function useDecisionTurnedDown(target: DecisionTarget | null): boolean {
  const key = target ? keyOf(target) : null;
  const read = useCallback(() => key !== null && (doubts.get(key)?.turnedDown ?? false), [key]);
  return useSyncExternalStore(subscribe, read, read);
}

/** Whether a decision on `target` went unanswered and is not known to have gone ([`Unconfirmed`]); `null` if not. Nothing is decided until it is. */
export function useDecisionUnconfirmed(target: DecisionTarget | null): Unconfirmed | null {
  const key = target ? keyOf(target) : null;
  const read = useCallback(() => (key === null ? null : (doubts.get(key)?.shut ?? null)), [key]);
  return useSyncExternalStore(subscribe, read, read);
}

/** Settled record for `target` when this tab lost a race (`409`) and the session confirmed it settled; `null` otherwise. */
export function useBeatenDecision<T>(target: DecisionTarget | null): BeatenDecision<T> | null {
  const key = target ? keyOf(target) : null;
  const read = useCallback(() => (key === null ? null : ((beaten.get(key) as BeatenDecision<T> | undefined) ?? null)), [key]);
  return useSyncExternalStore(subscribe, read, read);
}

/** Confirmed beaten decisions for a session and kind (`permission` or `question`), in insertion order. */
export function useSessionBeatenDecisions<T>(
  machine: MachineKey,
  kind: DecisionKind,
  session: { source: string; id: string } | null | undefined,
): readonly { requestId: string; record: T; ownDoubt: boolean }[] {
  const prefix = session ? `${kind}\n${machine}\n${session.source}/${session.id}\n` : null;
  const read = useCallback((): readonly { requestId: string; record: T; ownDoubt: boolean }[] => {
    if (prefix === null) return EMPTY_BEATEN as readonly { requestId: string; record: T; ownDoubt: boolean }[];
    const cached = beatenSessionCache.get(prefix);
    if (cached) return cached as readonly { requestId: string; record: T; ownDoubt: boolean }[];
    const items: { requestId: string; record: unknown; ownDoubt: boolean }[] = [];
    for (const [key, entry] of beaten) {
      if (key.startsWith(prefix)) items.push({ requestId: key.slice(prefix.length), record: entry.record, ownDoubt: entry.ownDoubt });
    }
    const result = items.length === 0 ? EMPTY_BEATEN : items;
    beatenSessionCache.set(prefix, result);
    return result as readonly { requestId: string; record: T; ownDoubt: boolean }[];
  }, [prefix]);
  return useSyncExternalStore(subscribe, read, read);
}

/** Nothing of this page's decisions is known any more, as in another page or this one loaded again; for tests. */
export function forgetDecisionsForTests(): void {
  flying.clear();
  doubts.clear();
  decided.clear();
  beaten.clear();
  changed();
}

/** How long a decision, and then a look at what became of it, may go unanswered; a test sets its own. */
export const decisionTiming = { timeoutMs: 20_000 };

/** The device did not answer a decision in time, and still shows the request open: it can be made again. */
export class DecisionTimedOut extends Error {
  constructor() {
    super("the device did not answer in time");
    this.name = "DecisionTimedOut";
  }
}

/** The device did not answer a decision in time, and a look could not tell that it is still open ([`Unconfirmed`]). */
export class DecisionUnconfirmed extends Error {
  constructor() {
    super("the device did not answer, and could not say whether it took the decision");
    this.name = "DecisionUnconfirmed";
  }
}

/** The device refused a decision as decided while the session's state took the request back, and a look finds it open: it can be made again. */
export class DecisionRefusedOpen extends Error {
  constructor() {
    super("the device turned this down, and shows it open again");
    this.name = "DecisionRefusedOpen";
  }
}

const TIMED_OUT = Symbol("timed out");

/** `run`, or `TIMED_OUT` after `ms` (its signal aborted), whether or not the transport heeds the signal. */
function within<T>(ms: number, run: (signal: AbortSignal) => Promise<T>): Promise<T | typeof TIMED_OUT> {
  const controller = new AbortController();
  let timer: ReturnType<typeof setTimeout> | undefined;
  const late = new Promise<typeof TIMED_OUT>((resolve) => {
    timer = setTimeout(() => {
      controller.abort(new DOMException("timed out", "TimeoutError"));
      resolve(TIMED_OUT);
    }, ms);
  });
  return Promise.race([run(controller.signal), late]).finally(() => clearTimeout(timer));
}

/** What a decision's round trip needs of its card. */
export interface DecisionRoute<T> {
  /** The device's record of the request as it is now; `null` when it lists it no more. */
  look: (signal: AbortSignal) => Promise<T | null>;
  /** Whether a record is still waiting for a decision. */
  open: (record: T) => boolean;
}

/**
 * A decision's round trip, bounded. A POST that is not answered in
 * [`decisionTiming`] is given up on, and the device is asked what became of
 * the request. Listed still open, the decision failed ([`DecisionTimedOut`])
 * and can be made again. Anything else, and nobody knows yet whether it went:
 * listed decided (this decision landing late, another screen's, or a moment
 * the device takes back), not listed, or not read at all. The request stays
 * shut ([`DecisionUnconfirmed`], [`useDecisionUnconfirmed`]) until a look
 * finds it open ([`lookAgain`]) or the session's state takes it back
 * ([`noteRecord`]). Sending it again unasked could decide twice.
 *
 * A refusal naming the request decided (`refused`, a `409`) is left to the
 * card ([`noteRefused`]), but not one that comes after the session's state
 * said more of the request while the POST was out: listed decided, say, and
 * then open again, taken back. The refusal may be older than that, so the
 * device is asked what it lists now, as for a decision that went unanswered;
 * listed open, it is [`DecisionRefusedOpen`]. Nothing is sent again.
 */
export async function sendDecision<T>(
  target: DecisionTarget,
  post: (signal: AbortSignal) => Promise<T>,
  route: DecisionRoute<T>,
  refused: (error: unknown) => boolean = () => false,
): Promise<T> {
  const key = keyOf(target);
  const sent = doubts.get(key)?.moved ?? 0;
  let answer: T | typeof TIMED_OUT;
  try {
    answer = await within(decisionTiming.timeoutMs, post);
  } catch (error) {
    const doubt = doubts.get(key);
    if (refused(error)) {
      if (doubt && !doubt.listed && doubt.moved !== sent) return lookAgain(target, route, true);
    } else {
      const held = doubt ?? { shut: null, listed: false, moved: 0 };
      if (!doubts.has(key)) keepDoubt(key, held);
      held.unanswered = true;
    }
    throw error;
  }
  if (answer === TIMED_OUT) {
    const held = doubts.get(key) ?? { shut: null, listed: false, moved: 0 };
    if (!doubts.has(key)) keepDoubt(key, held);
    held.unanswered = true;
    return lookAgain(target, route);
  }
  return answer;
}

/**
 * Ask the device what became of a decision on `target` that went unanswered
 * (or was `refused` as decided, see [`sendDecision`]); as [`sendDecision`],
 * it never settles one.
 */
export async function lookAgain<T>(target: DecisionTarget, route: DecisionRoute<T>, refused = false): Promise<never> {
  const key = keyOf(target);
  const sent = doubts.get(key)?.moved ?? 0;
  let record: T | null | typeof TIMED_OUT;
  try {
    record = await within(decisionTiming.timeoutMs, route.look);
  } catch {
    record = TIMED_OUT;
  }
  const doubt = doubts.get(key) ?? { shut: null, listed: false, moved: 0 };
  if (!doubts.has(key)) keepDoubt(key, doubt);
  // The session's state has said more of it since the look was sent: what the look read is older.
  if (doubt.moved !== sent) throw new DecisionUnconfirmed();
  if (record !== TIMED_OUT && record !== null && route.open(record)) {
    doubt.shut = null;
    doubt.listed = false;
    doubt.turnedDown = refused;
    doubt.beaten = undefined;
    beaten.delete(key);
    changed();
    throw refused ? new DecisionRefusedOpen() : new DecisionTimedOut();
  }
  doubt.shut = record !== TIMED_OUT && record !== null ? "seen" : "unknown";
  changed();
  throw new DecisionUnconfirmed();
}
