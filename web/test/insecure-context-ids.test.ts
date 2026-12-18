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

type Fill = <T extends ArrayBufferView | null>(array: T) => T;

/**
 * `globalThis.crypto` as an insecure context has it: random bytes, and no
 * `randomUUID`. The bytes are the runtime's, or `fill`'s for a test that
 * must know them.
 */
function insecureContext(t: TestContext, fill?: Fill): void {
  const real = Object.getOwnPropertyDescriptor(globalThis, "crypto");
  assert.ok(real, "the runtime has a crypto global");
  const secure = globalThis.crypto;
  const insecure = { getRandomValues: fill ?? (<T extends ArrayBufferView | null>(array: T): T => secure.getRandomValues(array)) };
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

test("pane ids over plain HTTP are the page's random bytes, one draw each, so a reload mints a new one", (t) => {
  // Counted bytes, not random ones: the test knows each id before it is minted.
  let draws = 0;
  insecureContext(t, (array) => {
    draws++;
    if (array) {
      const bytes = new Uint8Array(array.buffer, array.byteOffset, array.byteLength);
      bytes.fill(0);
      new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength).setUint32(0, draws);
    }
    return array;
  });
  const random = t.mock.method(Math, "random");
  const ids = Array.from({ length: 3 }, () => (parseLayout(undefined) as { id: string }).id);
  assert.equal(draws, 3, "one draw of the page's random bytes per id");
  assert.deepEqual(ids, ["pane-00000001", "pane-00000002", "pane-00000003"], "the id is those bytes, in hex");
  assert.equal(random.mock.callCount(), 0, "never Math.random while the page has random bytes");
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
