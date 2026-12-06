import assert from "node:assert/strict";
import test from "node:test";
import type { paths } from "../src/api/schema.js";
import { createTypedRouter } from "../fixtures/typed-router.js";

test("dispatches typed JSON routes with params, query, and JSON body", async () => {
  const router = createTypedRouter<paths>();
  let capturedId = "";
  let capturedLabel = "";

  router.on("patch", "/api/accounts/{id}", ({ params, body, reply }) => {
    capturedId = params.id;
    capturedLabel = body.label ?? "";
    if (params.id === "missing") return reply(404, { error: "account_not_found" });
    return {
      id: params.id,
      label: body.label ?? "Unnamed",
      provider: "claude",
      kind: "oauth_token",
      rotation: true,
      usageEnabled: true,
      rest: [],
      createdAt: "2026-10-15T10:00:00.000Z",
      updatedAt: "2026-10-15T10:05:00.000Z",
    };
  });

  const okRes = await router.handle(
    new Request("http://preview.invalid/api/accounts/acct%201", {
      method: "PATCH",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ label: "Renamed Account" }),
    }),
  );
  assert.equal(okRes.status, 200);
  assert.equal(capturedId, "acct 1");
  assert.equal(capturedLabel, "Renamed Account");
  const okBody = (await okRes.json()) as { id: string; label: string };
  assert.equal(okBody.label, "Renamed Account");

  const missRes = await router.handle(
    new Request("http://preview.invalid/api/accounts/missing", {
      method: "PATCH",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ label: "X" }),
    }),
  );
  assert.equal(missRes.status, 404);
  assert.deepEqual(await missRes.json(), { error: "account_not_found" });
});

test("static path segments take priority over parameter segments regardless of registration order", async () => {
  const router = createTypedRouter<paths>();
  let hit = "";

  // Register parameterized route first, then static route with the same depth.
  router.on("get", "/api/sessions/{source}/{id}", ({ params, reply }) => {
    hit = `param:${params.source}/${params.id}`;
    return reply(404, { error: "not_found" });
  });
  router.on("get", "/api/sessions/recent-cwds", () => {
    hit = "static:recent-cwds";
    return { cwds: ["/Users/alex/code/shop-api"] };
  });

  const res = await router.handle(new Request("http://preview.invalid/api/sessions/recent-cwds"));
  assert.equal(res.status, 200);
  assert.equal(hit, "static:recent-cwds");
  assert.deepEqual(await res.json(), { cwds: ["/Users/alex/code/shop-api"] });
});

test("returns 400 on malformed JSON body and 404 on unregistered routes", async () => {
  const router = createTypedRouter<paths>();
  router.on("put", "/api/sessions/{source}/{id}/pin", ({ body }) => ({ pinned: body.pinned }));

  const badJson = await router.handle(
    new Request("http://preview.invalid/api/sessions/claude/s-1/pin", {
      method: "PUT",
      headers: { "content-type": "application/json" },
      body: "{not-json",
    }),
  );
  assert.equal(badJson.status, 400);

  const unknown = await router.handle(new Request("http://preview.invalid/api/unknown/route"));
  assert.equal(unknown.status, 404);
  const body = (await unknown.json()) as { error: string };
  assert.equal(body.error, "mock_not_found");
});

test("supports multipart typed routes, OpenAPI-locked raw binary routes, and request interceptors", async () => {
  const router = createTypedRouter<paths>();

  router.on("post", "/api/uploads", async ({ request }) => {
    const form = await request.formData();
    const file = form.get("file");
    assert.ok(file instanceof Blob);
    const buf = await file.arrayBuffer();
    return {
      isImage: true,
      name: "diagram.png",
      path: "/Users/alex/.droppen/uploads/diagram.png",
      sizeBytes: buf.byteLength,
    };
  });

  const form = new FormData();
  form.append("file", new Blob(["png-bytes"], { type: "image/png" }), "diagram.png");
  const uploaded = await router.handle(
    new Request("http://preview.invalid/api/uploads", { method: "POST", body: form }),
  );
  assert.equal(uploaded.status, 200);
  assert.deepEqual(await uploaded.json(), {
    isImage: true,
    name: "diagram.png",
    path: "/Users/alex/.droppen/uploads/diagram.png",
    sizeBytes: 9,
  });

  router.onRaw("get", "/api/fs/download", ({ query }) =>
    new Response(`file:${query.path}`, { headers: { "content-type": "image/svg+xml" } }),
  );

  const raw = await router.handle(
    new Request("http://preview.invalid/api/fs/download?path=%2FUsers%2Falex%2Fdemo.svg&inline=true"),
  );
  assert.equal(raw.status, 200);
  assert.equal(raw.headers.get("content-type"), "image/svg+xml");
  assert.equal(await raw.text(), "file:/Users/alex/demo.svg");

  router.setInterceptor((_req, url) => {
    if (url.pathname === "/api/fs/download") {
      return new Response(JSON.stringify({ error: "machine_offline" }), {
        status: 503,
        headers: { "content-type": "application/json" },
      });
    }
    return null;
  });

  const injected = await router.handle(new Request("http://preview.invalid/api/fs/download?path=%2FUsers%2Falex%2Fdemo.svg"));
  assert.equal(injected.status, 503);
  assert.deepEqual(await injected.json(), { error: "machine_offline" });
});
