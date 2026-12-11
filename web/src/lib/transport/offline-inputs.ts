/*
 * A session's inputs answered from the offline copy while the machine is away
 * (`offline.ts`): `GET …/inputs` over the items the copy holds, worked out as
 * the machine works them out (`features/sessions/input-index.ts` is the port
 * of `crates/droppen-drive/src/inputs.rs`), numbered as the machine numbers
 * them. A copy that starts past item 0 lists nothing before where it starts,
 * and counts nothing there either: the rest is on the machine.
 *
 * Like the machine, it marks nothing seen; the query is refused where the
 * machine's would be (`InputsQuery`: an origin of its two, `u32` numbers).
 */
import { answerInputs, type InputOrigin, type InputsRequest, type SessionInputs } from "@/features/sessions/input-index";
import type { FeedCopy } from "@/lib/hub/streams";

/** The largest number the machine reads `before` and `limit` as (`u32`). */
const U32_MAX = 4_294_967_295;

/** The request a query asks, or why the machine would refuse it. */
export function inputsQueryOf(q: URLSearchParams): InputsRequest | { error: string } {
  const origin = q.get("origin");
  if (origin !== null && origin !== "person" && origin !== "peer") return { error: "origin must be person or peer" };
  const number = (name: string): number | null | { error: string } => {
    const raw = q.get(name);
    if (raw === null) return null;
    return /^\d+$/.test(raw) && Number(raw) <= U32_MAX ? Number(raw) : { error: `${name} must be a non-negative integer` };
  };
  const before = number("before");
  if (before !== null && typeof before === "object") return before;
  const limit = number("limit");
  if (limit !== null && typeof limit === "object") return limit;
  return { origin: origin as InputOrigin | null, before, limit };
}

/** The machine's answer to `request`, over what `copy` holds as of version `sig`. */
export function inputsIn(copy: Pick<FeedCopy, "items" | "startIndex" | "endIndex">, sig: string, request: InputsRequest): SessionInputs {
  return answerInputs(copy.items, copy.startIndex, sig, copy.endIndex, request);
}
