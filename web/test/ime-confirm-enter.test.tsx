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
  await act(async () => void compositionEnd(c));
  now += ime.COMPOSITION_END_GRACE_MS + 1;
  await act(async () => void c.dispatchEvent(keydown("Enter")));
  assert.deepEqual(seen, [false, true], "inside the window it is the candidate's; after it, a send");
});

/* ── the grace is the confirming key's, and nobody else's ──────────────── */

/** A field whose keydowns say whether each was a send, read off the clock the test moves. */
async function graceField(t: test.TestContext, modifier = false) {
  let now = 50_000;
  const clock = ime.imeClock.now;
  ime.imeClock.now = () => now;
  const seen: { key: string; send: boolean; ime: boolean; prevented: boolean }[] = [];
  const page = await harness.mountTree(
    <>
      <textarea
        data-field="g"
        onKeyDown={(e) => {
          const send = ime.isSendKeydown(e, modifier);
          if (send) e.preventDefault();
          seen.push({ key: e.key, send, ime: ime.isImeKeydown(e), prevented: e.defaultPrevented });
        }}
      />
      <button type="button" data-elsewhere="">elsewhere</button>
    </>,
    { withRouter: false },
  );
  let closed = false;
  const close = () => {
    if (closed) return;
    closed = true;
    page.unmount();
    ime.imeClock.now = clock;
  };
  t.after(close);
  const field = document.querySelector<HTMLTextAreaElement>('[data-field="g"]')!;
  return {
    field,
    seen,
    close,
    later: (ms: number) => {
      now += ms;
    },
    key: (event: KeyboardEvent, on: Element = field) => act(async () => void on.dispatchEvent(event)),
    keyup: (key: string) => act(async () => void field.dispatchEvent(new window.KeyboardEvent("keyup", { key, bubbles: true }))),
    end: () => act(async () => void compositionEnd(field)),
  };
}

test("the grace is spent on one key: a second Enter inside the window is the reader's", async (t) => {
  const g = await graceField(t);
  await g.end();
  await g.key(keydown("Enter"));
  g.later(30);
  await g.key(keydown("Enter"));
  assert.deepEqual(g.seen.map((s) => s.send), [false, true], "the candidate's Enter, then a send");
});

test("the input method's Enter held down: its repeats are the input method's too, until it is let go; pressed again, it sends", async (t) => {
  const g = await graceField(t);
  await g.end();
  await g.key(keydown("Enter"));
  // Held: the key repeats, past the window.
  g.later(500);
  await g.key(keydown("Enter", { repeat: true }));
  g.later(33);
  await g.key(keydown("Enter", { repeat: true }));
  assert.deepEqual(g.seen.map((s) => s.send), [false, false, false], "the candidate's Enter and its repeats send nothing");
  await g.keyup("Enter");
  g.later(40);
  await g.key(keydown("Enter"));
  assert.equal(g.seen.at(-1)?.send, true, "let go and pressed again: the reader's Enter sends");
});

test("Enter pressed anew after the input method's, its key-up not heard: the reader's, and so are its own repeats", async (t) => {
  const g = await graceField(t);
  await g.end();
  await g.key(keydown("Enter"));
  g.later(150);
  await g.key(keydown("Enter"));
  await g.key(keydown("Enter", { repeat: true }));
  assert.deepEqual(g.seen.map((s) => s.ime), [true, false, false], "only the candidate's Enter is the input method's");
});

for (const [other, name] of [
  ["Control", "Ctrl"],
  ["a", "another key"],
] as const) {
  test(`the input method's Enter held down, ${name} pressed and let go meanwhile: still held, its repeats send nothing`, async (t) => {
    const g = await graceField(t);
    await g.end();
    await g.key(keydown("Enter"));
    g.later(300);
    await g.key(keydown(other));
    if (other === "a") await act(async () => void g.field.dispatchEvent(new window.InputEvent("input", { bubbles: true, inputType: "insertText", data: "a" })));
    await g.keyup(other);
    g.later(33);
    await g.key(keydown("Enter", { repeat: true }));
    const enters = () => g.seen.filter((s) => s.key === "Enter").map((s) => s.send);
    assert.deepEqual(enters(), [false, false], `the held Enter's repeat after ${name} is still the input method's`);
    await g.keyup("Enter");
    await g.key(keydown("Enter"));
    assert.deepEqual(enters(), [false, false, true], "let go and pressed again: it sends");
  });
}

test("the input method's Enter held down when focus leaves the field: its key-up may go unheard, so the hold ends there", async (t) => {
  const g = await graceField(t);
  await g.end();
  await g.key(keydown("Enter"));
  g.later(300);
  await act(async () => void g.field.dispatchEvent(new window.FocusEvent("focusout", { bubbles: true })));
  await g.key(keydown("Enter", { repeat: true }));
  // A repeat is never a press here, so whose it is says it.
  assert.deepEqual(g.seen.map((s) => s.ime), [true, false], "after focus went, the field's Enter is the reader's");
});

test("a key let go ends the grace: a candidate picked with Space, and Enter 60 ms later, sends", async (t) => {
  const g = await graceField(t);
  // Chromium's order: the picking key's keydown is marked, the composition ends, the key comes up.
  await g.key(keydown(" ", { keyCode: 229 }));
  await g.end();
  await g.keyup(" ");
  g.later(60);
  await g.key(keydown("Enter"));
  assert.deepEqual(g.seen.at(-1), { key: "Enter", send: true, ime: false, prevented: true }, "the reader's Enter");
});

test("a character typed ends the grace: punctuation, then Enter, sends", async (t) => {
  for (const typed of ["key", "input"] as const) {
    const g = await graceField(t);
    try {
      await g.end();
      if (typed === "key") await g.key(keydown("."));
      else await act(async () => void g.field.dispatchEvent(new window.InputEvent("input", { bubbles: true, inputType: "insertText", data: "，" })));
      g.later(20);
      await g.key(keydown("Enter"));
      assert.equal(g.seen.at(-1)?.send, true, `after a ${typed === "key" ? "key" : "character"} the Enter is the reader's`);
    } finally {
      g.close();
    }
  }
});

test("only Enter and Esc take the grace, only on the field that composed, and a newline is left to the field", async (t) => {
  const g = await graceField(t, true);
  await g.end();
  await g.key(keydown("Tab"), g.field);
  assert.equal(g.seen.at(-1)?.ime, false, "another key is not the input method's");

  await g.end();
  const elsewhere = document.querySelector("[data-elsewhere]")!;
  let escapeElsewhere: boolean | null = null;
  const listen = (e: Event) => void (escapeElsewhere = ime.isImeKeydown(e as KeyboardEvent));
  elsewhere.addEventListener("keydown", listen);
  t.after(() => elsewhere.removeEventListener("keydown", listen));
  await g.key(keydown("Escape"), elsewhere);
  assert.equal(escapeElsewhere, false, "an Esc where the focus went next is the reader's");

  // Modifier+Enter sends here, so a plain Enter is a newline: the candidate's one
  // is not a send, and nothing stops the field taking it either.
  await g.end();
  const candidate = keydown("Enter");
  await g.key(candidate);
  assert.deepEqual(g.seen.at(-1), { key: "Enter", send: false, ime: true, prevented: false });
  g.later(10);
  const newline = keydown("Enter", { shiftKey: true });
  await g.key(newline);
  assert.deepEqual(g.seen.at(-1), { key: "Enter", send: false, ime: false, prevented: false }, "a newline the reader typed stays a newline");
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
