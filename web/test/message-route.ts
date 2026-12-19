// The device's `POST /api/sessions/{source}/{id}/message`, answered as its
// route answers it (`SendMessageResult`), for the composer tests' fake
// devices: what a composer does with the answer is only proven against the
// answer it really gets.

/** A `clientMessageId` as the device checks it (`idempotent::validate_id`): hex, in groups of 8-4-4-4-12. */
export const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

let seeded = 0;
/** An id the device takes, for a message a test puts in an outbox itself. */
export function seedId(): string {
  return `00000000-0000-4000-8000-${(++seeded).toString(16).padStart(12, "0")}`;
}

export interface MessageRoute {
  /** The answer to one message's body: a `Response` as the device sends it. */
  answer(body: Record<string, unknown>): Response;
  /** Every answer given that took a message (2xx), in order. */
  readonly answers: Record<string, unknown>[];
}

/**
 * The route: a `clientMessageId` that is not a UUID is refused (400); one
 * already taken is answered again as the first time, `duplicate`; a question
 * open (`asking()` says `true`) takes the message as its answer
 * (`answered: true`), or could not take it (`"lost"`: answered elsewhere a
 * moment before) and it went as an ordinary message (`answered: false`).
 */
export function messageRoute(opts: { asking?: () => boolean | "lost" } = {}): MessageRoute {
  const taken = new Map<string, Record<string, unknown>>();
  const answers: Record<string, unknown>[] = [];
  let n = 0;
  return {
    answers,
    answer(body) {
      const id = body.clientMessageId;
      if (typeof id !== "string" || !UUID.test(id)) return Response.json({ error: "invalid clientMessageId: expected a UUID" }, { status: 400 });
      const first = taken.get(id);
      const asking = opts.asking?.() ?? false;
      const answer = first
        ? { ...first, duplicate: true }
        : { accepted: true, queued: false, qid: `q-${++n}`, ...(asking === false ? {} : { answered: asking === true }) };
      if (!first) taken.set(id, answer);
      answers.push(answer);
      return Response.json(answer);
    },
  };
}
