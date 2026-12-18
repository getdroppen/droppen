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
 * What a look finds is not the last word, though. The device can list a
 * request decided for a moment and then give it back (an expired question's
 * answer is marked taken before its message is sent, and taken back if the
 * send fails), and a list can leave a request out. So a look lets a decision
 * be made again only when it lists the request still open; anything else keeps
 * the request shut ([`useDecisionUnconfirmed`]) until the session's own state
 * says it is decided ([`settleUnconfirmed`]) or a look finds it open.
 */
import { useCallback, useSyncExternalStore } from "react";
import type { MachineKey } from "@/lib/machines/key";

/** What a decision decides: the request, on its session, on its machine. */
export interface DecisionTarget {
  machine: MachineKey;
  source: string;
  id: string;
  requestId: string;
}

/** How many of the device's answers are kept: enough for every card on screen. */
const KEPT = 64;

const flying = new Set<string>();
/** Requests whose decision went unanswered, by what a look found: nothing it could read (`unknown`), or the request decided (`seen`). */
const unconfirmed = new Map<string, Unconfirmed>();
const decided = new Map<string, unknown>();
const listeners = new Set<() => void>();
const changed = () => {
  for (const listener of [...listeners]) listener();
};
const subscribe = (listener: () => void) => {
  listeners.add(listener);
  return () => void listeners.delete(listener);
};

const keyOf = (target: DecisionTarget) => `${target.machine}\n${target.source}/${target.id}\n${target.requestId}`;

/**
 * Take `target` for a decision: false when one is already on its way, from
 * any card, or when nobody knows whether the last one went ([`useDecisionUnconfirmed`]).
 * `look` takes it to ask the device that instead.
 */
export function takeDecision(target: DecisionTarget, look = false): boolean {
  const key = keyOf(target);
  if (flying.has(key) || unconfirmed.has(key) !== look) return false;
  flying.add(key);
  changed();
  return true;
}

/** The decision on `target` has settled, however it went: it can be made again (after a failure). */
export function releaseDecision(target: DecisionTarget): void {
  if (flying.delete(keyOf(target))) changed();
}

/** What the device answered for `target`: the request as it left it. */
export function noteDecided(target: DecisionTarget, record: unknown): void {
  const key = keyOf(target);
  decided.delete(key);
  decided.set(key, record);
  // Oldest first: the map keeps the order things were set in.
  for (const old of decided.keys()) {
    if (decided.size <= KEPT) break;
    decided.delete(old);
  }
  changed();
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

/** Whether a decision on `target` went unanswered and is not known to have gone ([`Unconfirmed`]); `null` if not. Nothing is decided until it is. */
export function useDecisionUnconfirmed(target: DecisionTarget | null): Unconfirmed | null {
  const key = target ? keyOf(target) : null;
  const read = useCallback(() => (key === null ? null : (unconfirmed.get(key) ?? null)), [key]);
  return useSyncExternalStore(subscribe, read, read);
}

/** The session's own state says `target` is decided: whatever a decision on it left unknown is known now. */
export function settleUnconfirmed(target: DecisionTarget): void {
  if (unconfirmed.delete(keyOf(target))) changed();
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
 * shut ([`DecisionUnconfirmed`], [`useDecisionUnconfirmed`]) until the
 * session's state says it is decided or a look finds it open ([`lookAgain`]).
 * Sending it again unasked could decide twice.
 */
export async function sendDecision<T>(target: DecisionTarget, post: (signal: AbortSignal) => Promise<T>, route: DecisionRoute<T>): Promise<T> {
  const answer = await within(decisionTiming.timeoutMs, post);
  return answer === TIMED_OUT ? lookAgain(target, route) : answer;
}

/** Ask the device what became of a decision on `target` that went unanswered; as [`sendDecision`], it never settles one. */
export async function lookAgain<T>(target: DecisionTarget, route: DecisionRoute<T>): Promise<never> {
  const key = keyOf(target);
  let record: T | null | typeof TIMED_OUT;
  try {
    record = await within(decisionTiming.timeoutMs, route.look);
  } catch {
    record = TIMED_OUT;
  }
  if (record !== TIMED_OUT && record !== null && route.open(record)) {
    if (unconfirmed.delete(key)) changed();
    throw new DecisionTimedOut();
  }
  const why: Unconfirmed = record !== TIMED_OUT && record !== null ? "seen" : "unknown";
  if (unconfirmed.get(key) !== why) {
    unconfirmed.set(key, why);
    changed();
  }
  throw new DecisionUnconfirmed();
}
