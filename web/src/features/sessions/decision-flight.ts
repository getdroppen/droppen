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

/** Take `target` for a decision: false when one is already on its way, from any card. */
export function takeDecision(target: DecisionTarget): boolean {
  const key = keyOf(target);
  if (flying.has(key)) return false;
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
