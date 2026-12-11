/**
 * Why a session's inputs could not be had from its server, and which servers
 * have no list to give at all: remembered for the server rather than for
 * each session, so one without the route is asked once, not once a session.
 */
import type { GlobalFeedState } from "@/app/global-feed";
import type { MachineKey } from "@/lib/machines/key";

/**
 * Why the server's list is not to be had: it does not exist there (`absent`,
 * remembered for the server), the device is offline (`offline`), or anything
 * else (`error`). Both of the last two are asked again later.
 */
export type InputsFailure = "absent" | "offline" | "error";

/** What a failed `GET …/inputs` means for the list, from its status and body. */
export function inputsFailureOf(status: number | null, body: unknown): InputsFailure {
  const error = typeof body === "object" && body !== null ? (body as { error?: unknown }).error : undefined;
  // The route's own 404: the session's transcript is not there (yet), which
  // says nothing of the server. An older server's is `not found`.
  if (status === 404 && error === "session not found") return "error";
  if (status === 404 || status === 400 || (status === 403 && error === "not_offered")) return "absent";
  if (status === 503) return "offline";
  return "error";
}

/**
 * The run of the server the machine's feed reached: its start time, which the
 * feed's `settings` frame carries on every connect. `null` before the first
 * one, and while the device's copy speaks for the server.
 */
export const selectServerRun = (state: GlobalFeedState): string | null =>
  state.settings && !state.settings.fromCopy ? state.settings.serverStartedAt : null;

/**
 * Servers with no list to give, and the run each said so in (`null`: before
 * the feed named one). A server gains the route only by starting again — an
 * upgrade is a restart — so a run other than the one marked is asked again.
 */
const absent = new Map<MachineKey, string | null>();

/** The server answered that it has no list: none of its sessions is asked again in this run. */
export function markNoList(machine: MachineKey, run: string | null): void {
  absent.set(machine, run);
}

/** Whether `run` of the server is known to have no list; `null` stands for the run last marked. */
export function hasNoList(machine: MachineKey, run: string | null): boolean {
  const marked = absent.get(machine);
  if (marked === undefined) return false;
  // Marked before the feed named its run: the first run it names is that one.
  if (marked === null) {
    if (run !== null) absent.set(machine, run);
    return true;
  }
  return run === null || run === marked;
}

/** Forget which servers had no list: for tests. */
export function forgetAbsentInputs(): void {
  absent.clear();
}
