/*
 * The hub API's `fetch`, as the connection log sees it (`HubApi`): split from
 * `api.ts` to keep that file within its size.
 */
import { connLog, errorFields, routeTemplate } from "@/lib/connection-log";

export type Fetch = (input: string, init?: RequestInit) => Promise<Response>;

/**
 * `fetch`, each request said in the connection log (`hub.req`) as its
 * answer's head comes in: its method, its route as a template
 * (`/v1/streams/{stream}/pages/{page}`: no ids, no query values, no origin),
 * the status, `ttfbMs` — how long until the head, not until the body ended —
 * and `declaredBytes`, the `Content-Length` the answer declared, if any: not
 * bytes received, and the same for an answer the browser's cache served
 * (`fetch` cannot tell). A checkpoint download says its pages' real bytes
 * and time itself (`stream.done`). A request that gets no answer says `ms`,
 * how long until it failed, and why. Never a header or a body.
 */
export function loggedFetch(fetchImpl: Fetch): Fetch {
  return async (input, init) => {
    const startedAt = performance.now();
    const method = init?.method ?? "GET";
    const route = routeTemplate(input);
    let res: Response;
    try {
      res = await fetchImpl(input, init);
    } catch (error) {
      connLog.emit("hub.req", { method, route, ms: performance.now() - startedAt, ...errorFields(error) }, "warn");
      throw error;
    }
    let declaredBytes: number | null = null;
    try {
      declaredBytes = Number(res.headers?.get?.("content-length") ?? "") || null;
    } catch {
      declaredBytes = null;
    }
    connLog.emit("hub.req", { method, route, status: res.status, ttfbMs: performance.now() - startedAt, declaredBytes }, res.status >= 400 ? "warn" : undefined);
    return res;
  };
}
