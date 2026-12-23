/*
 * Tasks that were to go off once the new one in their place was saved, and
 * could not be. The form says so, but it may have been left by then: kept
 * here, the list can say it too, until either of the two is off.
 */
import { useEffect, useSyncExternalStore } from "react";
import { useMachine } from "@/lib/machines/context";
import type { MachineKey } from "@/lib/machines/key";
import type { Schedule } from "./approval-model";

interface StillOn {
  old: string;
  /** The new one, which runs too. */
  made: string;
  reason: string;
}

export interface StillOnTask {
  old: Schedule;
  made: string;
  /** Why it stayed on. */
  reason: string;
}

const NONE: readonly StillOn[] = [];
const known = new Map<MachineKey, readonly StillOn[]>();
const watching = new Set<() => void>();

function keep(machine: MachineKey, pairs: readonly StillOn[]): void {
  known.set(machine, pairs);
  for (const tell of watching) tell();
}

export function noteStillOn(machine: MachineKey, pair: StillOn): void {
  keep(machine, [...(known.get(machine) ?? NONE).filter(({ old }) => old !== pair.old), pair]);
}

export function forgetStillOn(machine: MachineKey, old: string): void {
  const pairs = known.get(machine) ?? NONE;
  if (pairs.some((pair) => pair.old === old)) keep(machine, pairs.filter((pair) => pair.old !== old));
}

function watch(tell: () => void): () => void {
  watching.add(tell);
  return () => void watching.delete(tell);
}

/** The old tasks that are on beside the new ones, by `schedules`; null while there is no list to tell by. */
export function useStillOn(schedules: readonly Schedule[] | null): StillOnTask[] {
  const machine = useMachine();
  const pairs = useSyncExternalStore(watch, () => known.get(machine) ?? NONE);
  // Off once, it is over: whoever switches it on again later means to.
  useEffect(() => {
    const isOff = (id: string) => schedules?.some((schedule) => schedule.id === id && schedule.state !== "active");
    for (const { old, made } of pairs) if (isOff(old) || isOff(made)) forgetStillOn(machine, old);
  }, [machine, pairs, schedules]);
  const on = (id: string) => schedules?.find((schedule) => schedule.id === id && schedule.state === "active");
  return pairs.flatMap(({ old, made, reason }) => {
    const task = on(old);
    return task && on(made) ? [{ old: task, made, reason }] : [];
  });
}
