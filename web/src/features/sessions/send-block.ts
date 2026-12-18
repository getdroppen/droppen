import { useEffect, useRef } from "react";
import { ApiError, EXTERNAL_SESSION } from "@/api/errors";
import type { components } from "@/api/schema";

type SessionScope = components["schemas"]["SessionScope"];

/** What the composer shows instead of an input when a session is not ours. */
export interface ExternalSendBlock {
  /** The server's own sentence, or `null` when neither source carried one. */
  reason: string | null;
}

/**
 * Whether the composer is blocked on ownership, and what to say about it.
 *
 * Two ways to learn a session is not this server's, and they must end in the
 * same place: the state frame said so, or a send lost the race and came back
 * with `external_session`. A refusal is a snapshot of a moment rather than a
 * state, so the caller has to drop it once the session is ours again — see the
 * reset in `Composer`. Passing a spent refusal here would keep the block up
 * over a session that can now be sent to.
 */
export function externalSendBlock(input: {
  scope: SessionScope;
  /** The state frame's reason, meaningful only while that frame says external. */
  sendBlockReason: string | null;
  /** The last send's `external_session` refusal, or `null` when there was none. */
  refusal: { hint: string | null } | null;
}): ExternalSendBlock | null {
  const stated = input.scope === "external";
  if (!stated && input.refusal === null) return null;
  return {
    reason: (stated ? input.sendBlockReason : null) ?? input.refusal?.hint ?? null,
  };
}

/** A send's error, if it is the `external_session` refusal [`externalSendBlock`] shows. */
export function externalRefusal(error: unknown): ApiError | null {
  return error instanceof ApiError && error.code === EXTERNAL_SESSION ? error : null;
}

/**
 * Drops a send's `external_session` refusal once it is spent, as
 * [`externalSendBlock`] needs: when the state frame stops saying external,
 * which covers the session released by whoever owned it.
 *
 * Never while a send is out: there is no refusal to drop then, and a reset
 * would let go of the send under way. A frame that gave the session back
 * meanwhile is not forgotten, though: a refusal that lands after it describes
 * a moment before it, and used to keep the composer read-only until the scope
 * changed again. That one is dropped as the send settles, and the state read
 * again (`recheck`), so a session still not ours says so in its own frame.
 * Any other refusal stays, and the queue it paused with it.
 */
export function useSpentRefusalReset(
  scope: SessionScope,
  send: { isPending: boolean; error: unknown; reset: () => void },
  recheck: () => void,
) {
  const { isPending, reset } = send;
  const pending = useRef(isPending);
  pending.current = isPending;
  const givenBack = useRef(false);
  useEffect(() => {
    if (scope === "external") givenBack.current = false;
    else if (pending.current) givenBack.current = true;
    else reset();
  }, [scope, reset]);
  const refused = externalRefusal(send.error) !== null;
  const recheckRef = useRef(recheck);
  recheckRef.current = recheck;
  useEffect(() => {
    if (isPending) return;
    const spent = givenBack.current && refused;
    givenBack.current = false;
    if (spent) {
      reset();
      recheckRef.current();
    }
  }, [isPending, refused, reset]);
}
