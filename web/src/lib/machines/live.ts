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
    readonly online = false,
    readonly canManage = false,
  ) {
    super(message);
    this.name = "MachineLiveError";
  }
}

/** Shared live-connection wait budget across multi-relay handshake attempts. */
export const MACHINE_LIVE_TIMEOUT_MS = 30_000;

function refusalError(info: MachineInfo): MachineLiveError | null {
  if (info.live === "refused") {
    return new MachineLiveError(
      "refused",
      info.name,
      `${info.name} does not accept changes from this device`,
      info.state === "online",
      info.canManage,
    );
  }
  if (info.live === "stale") {
    return new MachineLiveError(
      "stale",
      info.name,
      `${info.name} is waiting for this device to be confirmed`,
      info.state === "online",
      info.canManage,
    );
  }
  return null;
}

/**
 * Hold `runtime` and resolve once its live channel is ready.
 *
 * Returns a release callback the caller must invoke in a `finally` block once
 * its request finishes. Rejects immediately without holding when the device is
 * known to be offline; when a prior refusal (`stale` or `refused`) is shown,
 * still calls `hold()` to trigger a fresh attempt and waits for that attempt's
 * outcome before rejecting. Also rejects on timeout or `signal` abort.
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
  if (initial.state === "offline") {
    throw new MachineLiveError("offline", initial.name, `${initial.name} is offline`);
  }

  const holdRef: { release: (() => void) | null } = { release: null };
  try {
    await new Promise<void>((resolve, reject) => {
      let settled = false;
      let timer: ReturnType<typeof setTimeout> | undefined;
      let off: (() => void) | undefined;
      const startedRefused = initial.live === "refused" || initial.live === "stale";
      let sawFreshAttempt = !startedRefused || initial.retrying === true;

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
        if (info.state === "offline") {
          done(() => reject(new MachineLiveError("offline", info.name, `${info.name} is offline`)));
          return;
        }
        if (info.retrying === true || info.live === "connecting" || info.live === "copy") {
          sawFreshAttempt = true;
          return;
        }
        const err = refusalError(info);
        if (err) {
          if (!sawFreshAttempt) {
            if (info.live !== initial.live) {
              sawFreshAttempt = true;
            } else {
              return;
            }
          }
          done(() => reject(err));
        }
      };

      signal?.addEventListener("abort", onAbort, { once: true });
      off = store.subscribe(check);
      timer = setTimeout(() => {
        const info = store.get();
        done(() =>
          reject(
            new MachineLiveError(
              "timeout",
              info.name,
              `${info.name} could not be reached in time`,
              info.state === "online",
            ),
          ),
        );
      }, timeoutMs);

      try {
        holdRef.release = runtime.hold();
      } catch (err) {
        done(() => reject(err));
        return;
      }
      // Re-check synchronously in case `runtime.hold()` switched state right away.
      check();
    });
    return holdRef.release!;
  } catch (err) {
    holdRef.release?.();
    throw err;
  }
}
