/*
 * A window that waits while another tab of the same browser gets in: one that
 * asked for a sign-in link (`features/cloud/email-sign-in.tsx`), which opened
 * in a tab of its own, or one that waits to be let in too
 * (`features/cloud/pairing-screen.tsx`). The two share one device. The window
 * hears of it from the browser itself — the kept session appearing, the tabs'
 * word to each other (`account/life.ts`) — and follows once the device is in
 * the account.
 *
 * The one that asked for a link does not go on before that. A device that
 * waits to be let in shows a code, and takes the keys that answer it from its
 * mailbox; two pages of one device doing so at once take each other's.
 *
 * The hub is asked only when the browser gave a reason to: at most every
 * {@link LOOK_GAP_MS}, longer after each failure, and not from a page nobody
 * sees (it hears a reason as it comes back into view).
 */
import { defaultLifeHints, type LifeHints } from "./account/life";
import { defaultStorage } from "./account-storage";
import { type HubSession, loadSession } from "./api";

/** The shortest time between two looks at the account. */
export const LOOK_GAP_MS = 5_000;
/** The longest a look that failed is put off. */
const LOOK_MAX_MS = 60_000;

export interface SignInElsewhere {
  /** Whether another tab signed this browser in (`true`), or out again. */
  onHeard?: (signedIn: boolean) => void;
  /** Whether the device `session` is of is in the account by now, and can read it. Rejects when that cannot be told. */
  isIn: (session: HubSession) => Promise<boolean>;
  /** It is: told once, and the watch ends. */
  onIn: () => void;
  /** Whether to look as the watch starts too, not only once there is a reason (a page that just looked itself). */
  atOnce?: boolean;
  hints?: LifeHints | null;
  gapMs?: number;
  visible?: () => boolean;
}

/** Watch until this browser is in the account, or the returned function is called. */
export function watchSignInElsewhere(deps: SignInElsewhere): () => void {
  const gap = deps.gapMs ?? LOOK_GAP_MS;
  const visible = deps.visible ?? (() => globalThis.document?.visibilityState !== "hidden");
  const hints = deps.hints === undefined ? defaultLifeHints(defaultStorage()) : deps.hints;
  let over = false;
  let heard = false;
  let looking = false;
  let asked = false;
  let failures = 0;
  let nextMs = 0;
  let timer: ReturnType<typeof setTimeout> | null = null;

  const stop = () => {
    over = true;
    if (timer) clearTimeout(timer);
    off?.();
  };
  const later = () => {
    if (timer || over) return;
    timer = setTimeout(
      () => {
        timer = null;
        void look();
      },
      Math.max(0, nextMs - Date.now()),
    );
    (timer as { unref?: () => void }).unref?.();
  };
  const look = async (): Promise<void> => {
    if (over || looking) return;
    const session = loadSession();
    if ((session !== null) !== heard) {
      heard = session !== null;
      deps.onHeard?.(heard);
    }
    if (!session || !visible()) return;
    if (Date.now() < nextMs) return later();
    looking = true;
    asked = false;
    let again = false;
    try {
      const is = await deps.isIn(session);
      failures = 0;
      if (is && !over) {
        stop();
        return deps.onIn();
      }
    } catch (error) {
      console.warn("sign-in: could not look whether this browser is in the account yet:", error);
      failures++;
      again = true;
    } finally {
      looking = false;
      nextMs = Date.now() + Math.min(gap * 2 ** failures, LOOK_MAX_MS);
    }
    // Something changed meanwhile, or this look brought no answer.
    if (again || asked) later();
  };
  const off = hints?.subscribe(() => {
    asked = true;
    void look();
  });
  if (deps.atOnce !== false) void look();
  return stop;
}
