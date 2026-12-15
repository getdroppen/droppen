// The new-chat form keeps its draft across being built anew.
//
// The layout on either side of the phone breakpoint (768px) is a different
// tree, so crossing it mounts the routed view — the new-chat form
// (`features/chat/chat-home.tsx`) — again, as a reload does. What was typed
// and attached there, and the backend it was for, is kept per device in
// `localStorage` (`features/chat/chat-home-draft.ts`) and comes back. A
// message that went out does not: it leaves the draft while its start is on
// its way, comes back with a refusal, and anything written after the press
// stays.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { propsOf, until } from "./live-dom.js";
import { bootLiveTest } from "./live-harness.js";

const { container, all, first, createRoot, QueryClient, QueryClientProvider, router, MachineProvider, LOCAL, registry } = await bootLiveTest({
  act: true,
});
const { GlobalFeedProvider } = await import("../src/app/global-feed.js");
const { constantStore } = await import("../src/lib/machines/store.js");
const { ChatHome } = await import("../src/features/chat/chat-home.js");
type Transport = import("../src/lib/transport/types.js").Transport;

const ACCOUNT = "11111111-1111-4111-8111-111111111111";
const UPLOADS = "/home/demo/.remote-hand/uploads/u1";
const KEY = "rh.draft.new-chat";

/** The device's answer to a chat start, held until the test lets it go. */
interface Gate {
  release: (answer: "accept" | "refuse") => void;
}

/** Chat starts the device was asked for, and the gate of the one waiting. */
let starts: Record<string, unknown>[] = [];
let gate: Gate | null = null;

/** The device answers the form's routes and uploads anything; a chat start waits for the test. */
function device(): Transport {
  const answers: Record<string, unknown> = {
    "/api/accounts": {
      accounts: [{
        id: ACCOUNT, label: "work", kind: "oauth_token", provider: "claude", usageEnabled: false,
        rotation: true, rest: [], createdAt: "2026-10-01T00:00:00Z", updatedAt: "2026-10-01T00:00:00Z",
      }],
      defaultAccountId: null,
      defaultCodexAccountId: null,
      local: {
        claude: { state: "unknown", rest: [], isDefault: false },
        codex: { state: "unknown", rest: [], isDefault: false },
      },
    },
    "/api/accounts/start": { accountId: ACCOUNT, reason: "default", model: "fable", placed: true },
    "/api/models": { models: [{ id: "fable", label: null, efforts: ["low", "high"], defaultEffort: "high" }], source: "cache" },
    "/api/composer-prefs": { defaults: {}, sessions: {} },
    "/api/prefs": { composerSend: "enter", sessionGrouping: "flat", transcriptStyle: "flat", fontSize: "default", language: "en" },
    "/api/stats/quota": { accounts: [], claude: null, codex: null },
    "/api/chat-provider": { baseUrl: "", hasKey: false, model: "" },
    "/api/chats": { chats: [] },
  };
  return {
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      if (url.pathname === "/api/uploads" && request.method === "POST") {
        const file = (await request.formData()).get("file") as File;
        return Response.json({ path: `${UPLOADS}/${file.name}`, name: file.name, isImage: file.type.startsWith("image/") });
      }
      if (url.pathname === "/api/chats/new" && request.method === "POST") {
        starts.push((await request.json()) as Record<string, unknown>);
        const answer = await new Promise<"accept" | "refuse">((resolve) => {
          gate = { release: resolve };
        });
        gate = null;
        return answer === "accept"
          ? Response.json({ kind: "claude", id: "chat-1" })
          : Response.json({ error: "the device is busy" }, { status: 400 });
      }
      const answer = answers[url.pathname];
      return answer === undefined ? Response.json({ error: "not here" }, { status: 404 }) : Response.json(answer);
    },
    socketUrl: async (path) => path,
    openSocket: () => ({ readyState: 0, binaryType: "blob", send() {}, close() {}, onopen: null, onmessage: null, onclose: null }),
  };
}

function reset() {
  registry.setShell("local", LOCAL);
  registry.openMachine(LOCAL, device(), {
    info: constantStore({ key: LOCAL, name: "studio", state: "online" as const, since: 0, canManage: true, live: "live" as const }),
    ensureLive: () => undefined,
    hold: () => () => undefined,
    dispose: () => undefined,
  });
  localStorage.clear();
  starts = [];
  gate = null;
}

/** The new-chat form at `/chat/new`, as the app routes it. */
async function mount() {
  const root = router.createRootRoute({ component: () => <router.Outlet /> });
  const chat = router.createRoute({ getParentRoute: () => root, path: "chat", component: () => <router.Outlet /> });
  const fresh = router.createRoute({ getParentRoute: () => chat, path: "new", component: ChatHome });
  const detail = router.createRoute({ getParentRoute: () => chat, path: "claude/$id", component: () => null });
  const routes = router.createRouter({
    routeTree: root.addChildren([chat.addChildren([fresh, detail])]),
    history: router.createMemoryHistory({ initialEntries: ["/chat/new"] }),
  });
  await routes.load();
  const errors: unknown[] = [];
  const page = createRoot(container as never, {
    onUncaughtError: (error) => void errors.push(error),
    onCaughtError: (error) => void errors.push(error),
  });
  const queries = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  await React.act(async () => {
    page.render(
      <QueryClientProvider client={queries}>
        <MachineProvider machine={LOCAL}>
          <GlobalFeedProvider>
            <router.RouterProvider router={routes} />
          </GlobalFeedProvider>
        </MachineProvider>
      </QueryClientProvider>,
    );
    await new Promise((resolve) => setTimeout(resolve, 30));
  });
  await until("the composer", () => !!textarea());
  return { unmount: () => React.act(async () => page.unmount()), errors };
}

const textarea = () => first((n) => n.nodeName === "TEXTAREA") as HTMLTextAreaElement | undefined;
const value = () => textarea()?.value ?? null;
const sendButton = () => first((n) => (n as Element).getAttribute("data-variant") === "primary");
const chips = () => all().filter((n) => n.hasAttribute("data-attachment"));
const tab = (name: string) => first((n) => n.getAttribute("role") === "tab" && (n.textContent ?? "").trim() === name);
const selected = () => all().find((n) => n.getAttribute("role") === "tab" && n.getAttribute("aria-selected") === "true")?.textContent?.trim();
const stored = () => {
  const raw = localStorage.getItem(KEY);
  return raw === null ? null : (JSON.parse(raw) as { text: string; attachments: { name: string }[]; backend: string });
};
const settle = () => React.act(async () => void (await new Promise((resolve) => setTimeout(resolve, 30))));

const type = async (text: string) => {
  await React.act(async () => {
    propsOf(textarea()!).onChange!({ target: { value: text } });
    await new Promise((resolve) => setTimeout(resolve, 10));
  });
};
const paste = async (file: File) => {
  await React.act(async () => {
    propsOf(textarea()!).onPaste!({ clipboardData: { files: [file] }, preventDefault() {} });
    await new Promise((resolve) => setTimeout(resolve, 10));
  });
};
const click = async (element: Element | undefined) => {
  assert.ok(element, "the control is on the page");
  await React.act(async () => {
    (element as HTMLElement).click();
    await new Promise((resolve) => setTimeout(resolve, 30));
  });
};
const notes = () => new File(["a line"], "notes.txt", { type: "text/plain" });
const send = async () => {
  await until("a sendable form", () => propsOf(sendButton()!).disabled === false);
  await click(sendButton());
  await until("the chat request", () => gate !== null);
};
const answer = async (verdict: "accept" | "refuse") => {
  gate!.release(verdict);
  await settle();
};

test("the words, the attachment and the backend come back when the form is built anew", async (t) => {
  reset();
  const before = await mount();
  await click(tab("codex"));
  await paste(notes());
  await until("the uploaded chip", () => chips().length === 1 && stored()?.attachments.length === 1);
  await type("draft for the codex chat");
  await settle();
  assert.deepEqual(stored(), {
    text: "draft for the codex chat",
    attachments: [{ path: `${UPLOADS}/notes.txt`, name: "notes.txt", isImage: false }],
    backend: "codex",
  });
  await before.unmount();

  const after = await mount();
  t.after(() => after.unmount());
  assert.equal(value(), "draft for the codex chat");
  assert.equal(selected(), "codex");
  assert.equal(chips().length, 1, "the uploaded attachment, as it was");
  assert.deepEqual([...before.errors, ...after.errors], []);
});

test("a sent message leaves the draft at once, and is gone once the start is accepted", async (t) => {
  reset();
  const view = await mount();
  t.after(() => view.unmount());
  await type("start a chat");
  await settle();
  assert.equal(stored()?.text, "start a chat");
  await send();
  await settle();
  // On its way: the box still shows it, the draft no longer has it, so a
  // form built anew now would not offer it a second time.
  assert.equal(value(), "start a chat");
  assert.equal(stored(), null);

  await answer("accept");
  await until("the box emptied", () => value() === "");
  assert.equal(stored(), null, "nothing left behind");
  assert.equal(starts.length, 1);
  assert.deepEqual(view.errors, []);
});

test("a form built anew while the start is on its way does not offer the message again", async (t) => {
  reset();
  const before = await mount();
  await type("only once");
  await send();
  await settle();
  await before.unmount();

  const after = await mount();
  t.after(() => after.unmount());
  assert.equal(value(), "");
  await answer("accept");
  assert.equal(stored(), null);
  assert.deepEqual(after.errors, []);
});

test("what is written after the press stays in the box and in the draft", async (t) => {
  reset();
  const view = await mount();
  t.after(() => view.unmount());
  await type("first message");
  await send();
  await type("first message, and a follow-up");
  await settle();
  assert.equal(stored()?.text, "first message, and a follow-up", "changed since the press: kept whole");

  await answer("accept");
  assert.equal(value(), "first message, and a follow-up");
  assert.equal(stored()?.text, "first message, and a follow-up");
  assert.deepEqual(view.errors, []);
});

test("a refused start puts the message and its attachment back in the draft", async (t) => {
  reset();
  const view = await mount();
  t.after(() => view.unmount());
  await paste(notes());
  await until("the uploaded chip", () => chips().length === 1 && stored()?.attachments.length === 1);
  await type("look at this");
  await send();
  await settle();
  assert.equal(stored(), null, "on its way: neither is in the draft");

  await answer("refuse");
  await until("the refusal", () => (container.textContent ?? "").includes("the device is busy"));
  await until("the attachment back", () => chips().length === 1);
  await settle();
  assert.equal(value(), "look at this");
  assert.deepEqual(stored(), {
    text: "look at this",
    attachments: [{ path: `${UPLOADS}/notes.txt`, name: "notes.txt", isImage: false }],
    backend: "claude",
  });
  assert.deepEqual(view.errors, []);
});

test("emptying the box removes the draft", async (t) => {
  reset();
  const view = await mount();
  t.after(() => view.unmount());
  await type("never mind");
  await settle();
  assert.equal(stored()?.text, "never mind");
  await type("");
  await settle();
  assert.equal(stored(), null);
  assert.deepEqual(view.errors, []);
});
