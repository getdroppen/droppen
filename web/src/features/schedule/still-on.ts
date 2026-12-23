/*
 * Tasks that were to go off once the new one in their place was saved, and
 * could not be. The form says so, but it may have been left by then: kept
 * here, the list can say it too, for as long as both are on.
 */
import { useSyncExternalStore } from "react";
import { useMachine } from "@/lib/machines/context";
import type { MachineKey } from "@/lib/machines/key";
import type { Schedule } from "./approval-model";

interface StillOn {
  old: string;
  /** The new one, which runs too. */
  made: string;
  reason: string;
}

const known = new Map<MachineKey, StillOn>();
const watching = new Set<() => void>();

export function noteStillOn(machine: MachineKey, pair: StillOn): void {
  known.set(machine, pair);
  for (const tell of watching) tell();
}

function watch(tell: () => void): () => void {
  watching.add(tell);
  return () => void watching.delete(tell);
}

/** The old task, and why it stayed on, while `schedules` have both of them on. */
export function useStillOn(schedules: readonly Schedule[]): { old: Schedule; reason: string } | null {
  const machine = useMachine();
  const pair = useSyncExternalStore(watch, () => known.get(machine));
  const on = (id: string | undefined) => schedules.find((schedule) => schedule.id === id && schedule.state === "active");
  const old = on(pair?.old);
  return pair && old && on(pair.made) ? { old, reason: pair.reason } : null;
}
