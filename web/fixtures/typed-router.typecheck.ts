/**
 * Compile-time type constraint verification for `createTypedRouter` and shared
 * WebSocket frame unions. Included by `web/tsconfig.json`, so every
 * `@ts-expect-error` below MUST remain a type error during `pnpm typecheck`.
 */
import type { paths as hubPaths } from "@/api/hub-schema";
import type { paths } from "@/api/schema";
import type { GlobalFeedServerFrame } from "@/app/global-feed";
import type { SessionFeedServerFrame } from "@/features/sessions/session-feed-state";
import { createTypedRouter } from "./typed-router";

const router = createTypedRouter<paths>();
const hubRouter = createTypedRouter<hubPaths>();

// 1. Unknown route path must fail typecheck.
// @ts-expect-error — route does not exist in OpenAPI paths
router.on("get", "/api/does-not-exist", () => ({ ok: true }));

// 2. Wrong HTTP method for an existing path must fail typecheck.
// @ts-expect-error — `/api/sessions` only allows GET (creation is POST /api/sessions/new)
router.on("post", "/api/sessions", () => ({ id: "x" }));

// 3. Wrong response payload field/shape must fail typecheck.
// @ts-expect-error — missing required fields on AuthStatus
router.on("get", "/api/auth/status", () => ({ authRequired: false }));

// 4. Wrong path parameter name must fail typecheck.
router.on("patch", "/api/accounts/{id}", ({ params, reply }) => {
  // @ts-expect-error — OpenAPI param is `id`, not `accountId`
  const bad: string = params.accountId;
  void bad;
  return reply(404, { error: "not_found" });
});

// 5. Wrong request body field must fail typecheck.
router.on("put", "/api/sessions/{source}/{id}/pin", ({ body }) => {
  // @ts-expect-error — SessionPin has `pinned`, not `starred`
  const bad: boolean = body.starred;
  void bad;
  return { pinned: body.pinned };
});

// 6. Undocumented response status code in `reply(...)` must fail typecheck.
router.on("get", "/api/prefs", ({ reply }) => {
  // @ts-expect-error — 418 is not a documented response status on GET /api/prefs
  return reply(418, { error: "teapot" });
});

// 7. Unknown query parameter name must fail typecheck.
router.on("get", "/api/sessions", ({ query }) => {
  // @ts-expect-error — `nonexistent` is not a documented query parameter on GET /api/sessions
  const bad: string | undefined = query.nonexistent;
  void bad;
  return { sessions: [], total: 0 };
});

// 8. `onRaw` must reject routes not defined in OpenAPI paths.
// @ts-expect-error — `/api/fs/raw` does not exist in OpenAPI paths (real route is `/api/fs/download`)
router.onRaw("get", "/api/fs/raw", () => new Response("ok"));

// 9. Multipart upload route `POST /api/uploads` must match OpenAPI `Attachment` response.
// @ts-expect-error — `Attachment` requires `isImage` and `sizeBytes`, not `size`
router.on("post", "/api/uploads", () => ({ path: "/Users/alex/.droppen/uploads/a.txt", name: "a.txt", size: 10 }));

// 10. Invalid WebSocket frame payloads must fail typecheck.
// @ts-expect-error — `sessions:snapshot` requires `sessions: SessionSummary[]`
export const badGlobalFrame: GlobalFeedServerFrame = { type: "sessions:snapshot" };

// @ts-expect-error — `delta` frame requires `sig`, `fromIndex`, `items`, `endIndex`, `totalItems`, `prefixFp`
export const badSessionFrame: SessionFeedServerFrame = { type: "delta", items: [] };

// 11. Hub OpenAPI router must reject unknown paths, wrong methods, bad params, and missing fields.
// @ts-expect-error — route does not exist in Hub OpenAPI paths
hubRouter.on("get", "/v1/not-a-hub-route", () => ({ ok: true }));

// @ts-expect-error — `/v1/me` only allows GET
hubRouter.on("post", "/v1/me", () => ({ account: "a-preview" }));

// @ts-expect-error — `Me` response requires devices, machines, email, chain_v3, credentials, etc.
hubRouter.on("get", "/v1/me", () => ({ account: "a-preview" }));

hubRouter.on("patch", "/v1/passkeys/{id}", ({ params, body }) => {
  // @ts-expect-error — path param is `id`, not `passkeyId`
  const badParam: string = params.passkeyId;
  // @ts-expect-error — Rename body has `label`, not `name`
  const badBody: string = body.name;
  void badParam;
  void badBody;
  return {
    id: params.id,
    label: body.label,
    provider: "Passkey",
    credential_id: "a",
    cred_hash: "00",
    backup_eligible: true,
    backup_state: true,
    prf: "yes",
    created_ms: 1,
    transports: [],
    unlock: "off",
  };
});
