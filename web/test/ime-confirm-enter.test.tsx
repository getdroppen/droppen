// The Enter that confirms an input method's candidate is the input method's,
// not the field's. Chromium marks it (`isComposing`, or `keyCode` 229), but
// Safari and the macOS app's WKWebView end some CJK input methods'
// composition first and then deliver that Enter as an ordinary keydown —
// `isComposing` false, `keyCode` 13 — a few milliseconds later. Read as a
// send, half a sentence went to the agent; read as a submit, the Files path
// bar jumped to a folder nobody typed. And a key held down repeats its
// keydown: one press is one message.
//
// The events here are the ones such an input method fires, in that order.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { bootLiveTest } from "./live-harness.js";

const harness = await bootLiveTest({ act: true, resizeObserver: true });
const { act } = await import("react");
const ime = await import("../src/lib/ime.js");
const { ApiChatViewInner } = await import("../src/features/chat/api-chat-view.js");
const { FilesBrowser } = await import("../src/features/files/files-view.js");
type Transport = import("../src/lib/transport/index.js").Transport;

const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));
const settle = (ms = 30) => act(async () => void (await sleep(ms)));

/** A keydown as the browser builds it, with the legacy `keyCode` an input method sets. */
function keydown(key: string, init: { keyCode?: number; repeat?: boolean; isComposing?: boolean; shiftKey?: boolean } = {}): KeyboardEvent {
  const event = new window.KeyboardEvent("keydown", { key, bubbles: true, cancelable: true, repeat: init.repeat ?? false, shiftKey: init.shiftKey ?? false });
  Object.defineProperty(event, "keyCode", { value: init.keyCode ?? (key === "Enter" ? 13 : key === "Escape" ? 27 : 0) });
  if (init.isComposing) Object.defineProperty(event, "isComposing", { value: true });
  return event;
}

/** A composition that ends on `field`, as the input method commits the candidate. */
function compositionEnd(field: HTMLElement, data = "你好") {
  field.dispatchEvent(new window.CompositionEvent("compositionend", { bubbles: true, data }));
}

const nativeTextareaValue = Object.getOwnPropertyDescriptor(window.HTMLTextAreaElement.prototype, "value")!.set!;
const nativeInputValue = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, "value")!.set!;
function type(field: HTMLTextAreaElement | HTMLInputElement, value: string) {
  (field instanceof window.HTMLTextAreaElement ? nativeTextareaValue : nativeInputValue).call(field, value);
  field.dispatchEvent(new window.Event("input", { bubbles: true }));
}

test("an Enter just after a composition ended on the same field is the input method's, and a held one is not a second press", async (t) => {
  const seen: { field: string; send: boolean; ime: boolean }[] = [];
  function Fields() {
    const record = (field: string) => (e: React.KeyboardEvent<HTMLTextAreaElement>) =>
      void seen.push({ field, send: ime.isSendKeydown(e, false), ime: ime.isImeKeydown(e) });
    return (
      <>
        <textarea data-field="a" onKeyDown={record("a")} />
        <textarea data-field="b" onKeyDown={record("b")} />
      </>
    );
  }
  const page = await harness.mountTree(<Fields />, { withRouter: false });
  t.after(() => page.unmount());
  const a = document.querySelector<HTMLTextAreaElement>('[data-field="a"]')!;
  const b = document.querySelector<HTMLTextAreaElement>('[data-field="b"]')!;

  // WebKit's order: compositionend, then the confirming Enter as a plain keydown.
  await act(async () => {
    compositionEnd(a);
    a.dispatchEvent(keydown("Enter"));
  });
  assert.deepEqual(seen.at(-1), { field: "a", send: false, ime: true }, "the candidate's Enter does not send");

  // Another field is not the one that was composing.
  await act(async () => void b.dispatchEvent(keydown("Enter")));
  assert.deepEqual(seen.at(-1), { field: "b", send: true, ime: false }, "an Enter elsewhere still sends");

  // The legacy markers still count.
  await act(async () => void b.dispatchEvent(keydown("Enter", { keyCode: 229 })));
  assert.equal(seen.at(-1)?.send, false, "keyCode 229 is the input method's");
  await act(async () => void b.dispatchEvent(keydown("Enter", { isComposing: true })));
  assert.equal(seen.at(-1)?.send, false, "isComposing is the input method's");

  // Held down: the first keydown sends, its repeats do not.
  await act(async () => void b.dispatchEvent(keydown("Enter", { repeat: true })));
  assert.deepEqual(seen.at(-1), { field: "b", send: false, ime: false }, "a repeat is not a press");
});

test("past the grace window an Enter on the field that composed is the reader's again", async (t) => {
  let now = 10_000;
  const clock = ime.imeClock.now;
  ime.imeClock.now = () => now;
  t.after(() => {
    ime.imeClock.now = clock;
  });
  const seen: boolean[] = [];
  const page = await harness.mountTree(<textarea data-field="c" onKeyDown={(e) => void seen.push(ime.isSendKeydown(e, false))} />, { withRouter: false });
  t.after(() => page.unmount());
  const c = document.querySelector<HTMLTextAreaElement>('[data-field="c"]')!;
  await act(async () => void compositionEnd(c));
  now += ime.COMPOSITION_END_GRACE_MS - 1;
  await act(async () => void c.dispatchEvent(keydown("Enter")));
  now += 2;
  await act(async () => void c.dispatchEvent(keydown("Enter")));
  assert.deepEqual(seen, [false, true], "inside the window it is the candidate's; after it, a send");
});

/* ── the instant chat's API composer ────────────────────────────────────── */

test("the API chat box: the candidate's Enter sends nothing, and a held Enter sends once and types no newlines", async (t) => {
  const posted: string[] = [];
  const transport: Transport = {
    fetch: async (request: Request) => {
      const url = new URL(request.url, "http://device.test");
      if (url.pathname === "/api/prefs") return Response.json({ composerSend: "enter", transcriptStyle: "flat" });
      if (url.pathname === "/api/api-chats/chat-ime" && request.method === "GET") {
        return Response.json({ id: "chat-ime", title: "Demo chat", model: "demo-model", messages: [] });
      }
      if (url.pathname === "/api/api-chats/chat-ime/message" && request.method === "POST") {
        posted.push(((await request.json()) as { text: string }).text);
        const body = `data: ${JSON.stringify({ type: "done" })}\n\n`;
        return new Response(body, { status: 200, headers: { "content-type": "text/event-stream" } });
      }
      return Response.json({});
    },
    socketUrl: async (path) => path,
    openSocket: harness.noopSocket,
  };
  harness.openLocalMachine(transport);
  const page = await harness.mountTree(<ApiChatViewInner id="chat-ime" />, { flushMs: 80 });
  t.after(() => page.unmount());
  const box = document.querySelector<HTMLTextAreaElement>("textarea");
  assert.ok(box, "the chat's message box");

  await act(async () => {
    type(box, "ni hao");
    compositionEnd(box);
    type(box, "你好");
    box.dispatchEvent(keydown("Enter"));
  });
  await settle(60);
  assert.deepEqual(posted, [], "the candidate's Enter is not a send");
  assert.equal(box.value, "你好", "and the text stays in the box");

  // Well after the composition, the reader's Enter sends, and holding it on does not.
  await act(async () => void (await sleep(ime.COMPOSITION_END_GRACE_MS + 20)));
  const press = keydown("Enter");
  const held = [keydown("Enter", { repeat: true }), keydown("Enter", { repeat: true })];
  await act(async () => {
    box.dispatchEvent(press);
    for (const repeat of held) box.dispatchEvent(repeat);
  });
  await settle(80);
  assert.deepEqual(posted, ["你好"], "one press, one message");
  assert.ok(press.defaultPrevented, "the press is the send, not a newline");
  assert.ok(held.every((repeat) => repeat.defaultPrevented), "the repeats are swallowed, not typed into the emptied box");
});

/* ── the Files path bar ─────────────────────────────────────────────────── */

test("the Files path bar: the candidate's Enter does not open a folder; the reader's Enter does", async (t) => {
  const transport: Transport = {
    fetch: async (request: Request) => {
      const url = new URL(request.url, "http://device.test");
      if (url.pathname === "/api/fs/list") {
        return Response.json({ path: "/home/demo", parent: "/home", entries: [] });
      }
      if (url.pathname === "/api/settings") return Response.json({ homeDir: "/home/demo" });
      return Response.json({});
    },
    socketUrl: async (path) => path,
    openSocket: harness.noopSocket,
  };
  harness.openLocalMachine(transport);
  // jsdom lays nothing out, and has no `scrollTo` for the list to reset with.
  window.HTMLElement.prototype.scrollTo ??= () => undefined;
  const opened: (string | undefined)[] = [];
  const page = await harness.mountTree(
    <FilesBrowser location={{ path: "/home/demo" }} onNavigate={(next, replace) => void (replace || opened.push(next.path))} />,
    { flushMs: 60 },
  );
  t.after(() => page.unmount());
  const bar = document.querySelector<HTMLInputElement>('input[aria-label="directory path"]');
  assert.ok(bar, "the path bar");
  const form = bar.closest("form");
  assert.ok(form, "inside its form");

  /** Enter in a form field submits it unless the keydown is cancelled: the browser's implicit submission. */
  const enter = (event: KeyboardEvent) => {
    bar.dispatchEvent(event);
    if (!event.defaultPrevented) form.requestSubmit();
  };

  await act(async () => {
    type(bar, "/home/demo/wen");
    compositionEnd(bar, "文档");
    type(bar, "/home/demo/文档");
    enter(keydown("Enter"));
  });
  await settle();
  assert.deepEqual(opened, [], "the candidate's Enter does not navigate");

  await act(async () => void enter(keydown("Enter", { keyCode: 229 })));
  assert.deepEqual(opened, [], "nor does one marked 229");

  await act(async () => void (await sleep(ime.COMPOSITION_END_GRACE_MS + 20)));
  await act(async () => void enter(keydown("Enter")));
  assert.deepEqual(opened, ["/home/demo/文档"], "the reader's Enter opens the folder typed");
});
