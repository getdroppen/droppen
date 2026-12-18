// A page reached over plain HTTP on a LAN (`http://<device>:8787`) is not a
// secure context, and there `crypto.randomUUID` does not exist at all — only
// `getRandomValues` does. Every id the web mints has to come from a helper that
// works there too: a split, a fresh screen and a message id alike.
import assert from "node:assert/strict";
import test, { type TestContext } from "node:test";
import { paneTreeApi, reducePaneTree, type PaneTreeState } from "../src/app/pane-tree.js";
import { parseLayout } from "../src/app/screen-sync.js";
import { newClientMessageId } from "../src/features/sessions/send-receipts.js";

const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;

/** `globalThis.crypto` as an insecure context has it: random bytes, and no `randomUUID`. */
function insecureContext(t: TestContext): void {
  const real = Object.getOwnPropertyDescriptor(globalThis, "crypto");
  assert.ok(real, "the runtime has a crypto global");
  const secure = globalThis.crypto;
  const insecure = { getRandomValues: <T extends ArrayBufferView | null>(array: T): T => secure.getRandomValues(array) };
  Object.defineProperty(globalThis, "crypto", { value: insecure, configurable: true, writable: true });
  t.after(() => Object.defineProperty(globalThis, "crypto", real));
}

test("splitting a pane over plain HTTP mints its ids instead of throwing", (t) => {
  insecureContext(t);
  let state: PaneTreeState = { root: { type: "leaf", id: "main", content: { kind: "main" } }, focusedId: "main" };
  const api = paneTreeApi(state, (action) => {
    state = reducePaneTree(state, action, "main");
  });
  assert.doesNotThrow(() => api.splitFocused("row"));
  assert.equal(state.root.type, "split");
  if (state.root.type !== "split") return;
  assert.match(state.root.id, /^split-[0-9a-f]{8}$/);
  assert.match(state.root.children[1].id, /^pane-[0-9a-f]{8}$/);
  assert.notEqual(state.root.children[1].id, "main");
});

test("a screen with no layout yet opens on a picker over plain HTTP", (t) => {
  insecureContext(t);
  let leaf: ReturnType<typeof parseLayout> | undefined;
  assert.doesNotThrow(() => {
    leaf = parseLayout(null);
  });
  assert.ok(leaf && leaf.type === "leaf");
  assert.match(leaf.id, /^pane-[0-9a-f]{8}$/);
  assert.deepEqual(leaf.content, { kind: "picker" });
});

test("pane ids stay random over plain HTTP: a reload never mints one already in the tree", (t) => {
  insecureContext(t);
  const ids = new Set(Array.from({ length: 200 }, () => (parseLayout(undefined) as { id: string }).id));
  assert.equal(ids.size, 200);
});

test("the shared id helper: randomUUID where it exists, random bytes where not, Math.random as the last resort", async () => {
  const { randomUuid } = await import("../src/lib/random-id.js");
  assert.equal(randomUuid({ randomUUID: () => "11111111-2222-4333-8444-555555555555" }), "11111111-2222-4333-8444-555555555555");
  const zeros = randomUuid({ getRandomValues: <T extends ArrayBufferView | null>(array: T): T => array });
  assert.equal(zeros, "00000000-0000-4000-8000-000000000000", "version and variant bits are set on whatever the bytes were");
  assert.match(randomUuid(undefined), UUID);
  assert.match(randomUuid({}), UUID);
  // The message ids are the same helper's, so a send over plain HTTP still carries one.
  assert.match(newClientMessageId({ getRandomValues: <T extends ArrayBufferView | null>(array: T): T => array }), UUID);
});
