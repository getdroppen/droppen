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
const unconfirmed = new Set<string>();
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

/** Whether a decision on `target` went unanswered and the device could not say what became of it: nothing is decided until it can. */
export function useDecisionUnconfirmed(target: DecisionTarget | null): boolean {
  const key = target ? keyOf(target) : null;
  const read = useCallback(() => key !== null && unconfirmed.has(key), [key]);
  return useSyncExternalStore(subscribe, read, read);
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

/** The device did not answer a decision in time, and could not be asked what became of it. */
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
 * the request: decided (this decision landed late, or another screen's did)
 * and the card settles on that; still open, and it failed
 * ([`DecisionTimedOut`]) and can be made again. If the device cannot say
 * either, nobody knows whether it went: the request stays shut
 * ([`DecisionUnconfirmed`], [`useDecisionUnconfirmed`]) until a look says
 * ([`lookAgain`]). Sending it again unasked could decide twice.
 */
export async function sendDecision<T>(target: DecisionTarget, post: (signal: AbortSignal) => Promise<T>, route: DecisionRoute<T>): Promise<T> {
  const answer = await within(decisionTiming.timeoutMs, post);
  return answer === TIMED_OUT ? lookAgain(target, route) : answer;
}

/** Ask the device what became of a decision on `target` that went unanswered; as [`sendDecision`]. */
export async function lookAgain<T>(target: DecisionTarget, route: DecisionRoute<T>): Promise<T> {
  const key = keyOf(target);
  let record: T | null | typeof TIMED_OUT;
  try {
    record = await within(decisionTiming.timeoutMs, route.look);
  } catch {
    record = TIMED_OUT;
  }
  if (record === TIMED_OUT) {
    unconfirmed.add(key);
    changed();
    throw new DecisionUnconfirmed();
  }
  if (unconfirmed.delete(key)) changed();
  if (record !== null && !route.open(record)) return record;
  throw new DecisionTimedOut();
}
