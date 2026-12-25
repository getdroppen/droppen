/*
 * Hold a machine and wait until its live end-to-end channel is up (`info.live === "live"`),
 * for actions that target the home/main device while the user is viewing another computer.
 */
import type { MachineInfo, MachineRuntime } from "./runtime";

export type MachineLiveErrorKind = "offline" | "timeout" | "refused" | "stale";

export class MachineLiveError extends Error {
  constructor(
    readonly kind: MachineLiveErrorKind,
    readonly machineName: string,
    message: string,
  ) {
    super(message);
    this.name = "MachineLiveError";
  }
}

export const MACHINE_LIVE_TIMEOUT_MS = 15_000;

function terminalFailure(info: MachineInfo): MachineLiveError | null {
  if (info.live === "refused") {
    return new MachineLiveError("refused", info.name, `${info.name} does not accept changes from this device`);
  }
  if (info.live === "stale") {
    return new MachineLiveError("stale", info.name, `${info.name} is waiting for this device to be confirmed`);
  }
  if (info.state === "offline") {
    return new MachineLiveError("offline", info.name, `${info.name} is offline`);
  }
  return null;
}

/**
 * Hold `runtime` and resolve once its live channel is ready.
 *
 * Returns a release callback the caller must invoke in a `finally` block once
 * its request finishes. Rejects with {@link MachineLiveError} when the device
 * is offline, refuses control, is stale/unconfirmed, or does not connect in
 * time (and with `AbortError` if `signal` aborts).
 */
export async function acquireMachineLive(
  runtime: Pick<MachineRuntime, "hold" | "info">,
  opts: { timeoutMs?: number; signal?: AbortSignal } = {},
): Promise<() => void> {
  const timeoutMs = opts.timeoutMs ?? MACHINE_LIVE_TIMEOUT_MS;
  const signal = opts.signal;
  if (signal?.aborted) {
    throw new DOMException("Aborted", "AbortError");
  }

  const store = runtime.info();
  const initial = store.get();
  if (initial.live === "live") {
    return runtime.hold();
  }
  const immediate = terminalFailure(initial);
  if (immediate) throw immediate;

  const release = runtime.hold();
  try {
    await new Promise<void>((resolve, reject) => {
      let settled = false;
      let timer: ReturnType<typeof setTimeout> | undefined;
      let off: (() => void) | undefined;
      const cleanup = () => {
        if (timer !== undefined) clearTimeout(timer);
        off?.();
        signal?.removeEventListener("abort", onAbort);
      };
      const done = (fn: () => void) => {
        if (settled) return;
        settled = true;
        cleanup();
        fn();
      };
      const onAbort = () => done(() => reject(new DOMException("Aborted", "AbortError")));
      const check = () => {
        const info = store.get();
        if (info.live === "live") {
          done(resolve);
          return;
        }
        const err = terminalFailure(info);
        if (err) done(() => reject(err));
      };
      signal?.addEventListener("abort", onAbort, { once: true });
      off = store.subscribe(check);
      timer = setTimeout(() => {
        const info = store.get();
        done(() => reject(new MachineLiveError("timeout", info.name, `${info.name} could not be reached in time`)));
      }, timeoutMs);
      // Re-check synchronously in case `runtime.hold()` switched `live` right away.
      check();
    });
    return release;
  } catch (err) {
    release();
    throw err;
  }
}
