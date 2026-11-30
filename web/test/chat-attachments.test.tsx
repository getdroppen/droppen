// Instant chats take the attachments sessions take.
//
// The new-chat form (`features/chat/chat-home.tsx`) is the shared session
// composer, so a picture pasted into it is uploaded at once and the start
// request carries `images`/`files` exactly as `/api/sessions/new` does. The
// api backend's provider call is text-only: it offers no attach control, and
// switching to it takes what is attached out with a visible note. A CLI
// chat's follow-up composer (`features/sessions/composer.tsx`) offers the
// same controls for both CLIs, because both can read what is attached. And a
// chat the device started but has not listed yet is waited for, not resent:
// the form says it is still starting and opens it when it shows up.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { domTree, installLiveDom, propsOf, until } from "./live-dom.js";

const container = installLiveDom({ act: true });
// Relative requests (`/api/uploads`) resolve as on a page.
(globalThis as Record<symbol, unknown>)[Symbol.for("undici.globalOrigin.1")] = new URL("http://device.test");
const { all, first } = domTree(container);

const i18next = (await import("i18next")).default;
const { initReactI18next } = await import("react-i18next");
await i18next.use(initReactI18next).init({
  lng: "en",
  resources: {},
  keySeparator: false,
  nsSeparator: false,
  interpolation: { escapeValue: false },
});

const { createRoot } = await import("react-dom/client");
const { QueryClient, QueryClientProvider } = await import("@tanstack/react-query");
const router = await import("@tanstack/react-router");
const { GlobalFeedProvider } = await import("../src/app/global-feed.js");
const { MachineProvider } = await import("../src/lib/machines/context.js");
const { LOCAL } = await import("../src/lib/machines/key.js");
const registry = await import("../src/lib/machines/registry.js");
const { constantStore } = await import("../src/lib/machines/store.js");
const { ChatHome } = await import("../src/features/chat/chat-home.js");
const { Composer } = await import("../src/features/sessions/composer.js");
const { createDraftStore } = await import("../src/features/sessions/stream-draft.js");
const { setDiscoveryPatienceForTests } = await import("../src/features/sessions/use-create-conversation.js");
type Transport = import("../src/lib/transport/types.js").Transport;
type FeedState = import("../src/features/sessions/session-feed-pool.js").FeedState;
type SessionSummary = import("../src/api/schema.js").components["schemas"]["SessionSummary"];

const ACCOUNT = "11111111-1111-4111-8111-111111111111";
const UPLOADS = "/home/demo/.remote-hand/uploads/u1";

/** What the device was asked to do. */
interface Sent {
  method: string;
  path: string;
  body: unknown;
  streamClass?: string;
}

/** The chats the device lists: a started one shows up when a test says so. */
let listedChats: unknown[] = [];

/** The device answers the chat form's routes, uploads anything, and starts a chat as `chat-1`. */
function device(sent: Sent[]): Transport {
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
  };
  return {
    fetch: async (request: Request, options?: { class?: string }) => {
      const url = new URL(request.url);
      if (url.pathname === "/api/uploads" && request.method === "POST") {
        const file = (await request.formData()).get("file") as File;
        sent.push({ method: "POST", path: url.pathname, body: file.name, streamClass: options?.class });
        return Response.json({ path: `${UPLOADS}/${file.name}`, name: file.name, isImage: file.type.startsWith("image/") });
      }
      if (url.pathname.endsWith("/message") && request.method === "POST") {
        const body = (await request.json()) as { files?: string[] };
        sent.push({ method: "POST", path: url.pathname, body });
        const refused = (body.files ?? []).find((path) => path.endsWith(".bin"));
        if (refused) {
          return Response.json(
            { error: `${refused.split("/").pop()} is not a UTF-8 text file` },
            { status: 400 },
          );
        }
        return Response.json({ accepted: true, queued: false });
      }
      if (url.pathname === "/api/chats/new" && request.method === "POST") {
        const body = (await request.json()) as { backend?: string; files?: string[] };
        sent.push({ method: "POST", path: url.pathname, body });
        // The server refuses what a tool-less claude chat cannot inline.
        const refused = (body.files ?? []).find((path) => path.endsWith(".bin"));
        if (refused) {
          return Response.json(
            { error: `${refused.split("/").pop()} is not a UTF-8 text file a claude chat can take` },
            { status: 400 },
          );
        }
        return Response.json({ kind: "claude", id: "chat-1" });
      }
      if (url.pathname === "/api/chats") return Response.json({ chats: listedChats });
      const answer = answers[url.pathname];
      return answer === undefined ? Response.json({ error: "not here" }, { status: 404 }) : Response.json(answer);
    },
    socketUrl: async (path) => path,
    openSocket: () => ({ readyState: 0, binaryType: "blob", send() {}, close() {}, onopen: null, onmessage: null, onclose: null }),
  };
}

function reset(sent: Sent[]) {
  registry.setShell("local", LOCAL);
  registry.openMachine(LOCAL, device(sent), {
    info: constantStore({ key: LOCAL, name: "studio", state: "online" as const, since: 0, canManage: true, live: "live" as const }),
    ensureLive: () => undefined,
    hold: () => () => undefined,
    dispose: () => undefined,
  });
  localStorage.clear();
  listedChats = [];
}

/** The app's chat routes around the real form, at `/chat/new`. */
async function mount(path: string, extra?: (props: Record<string, never>) => React.ReactNode) {
  const root = router.createRootRoute({ component: () => <router.Outlet /> });
  const chat = router.createRoute({ getParentRoute: () => root, path: "chat", component: () => <router.Outlet /> });
  const index = router.createRoute({ getParentRoute: () => chat, path: "/", component: ChatHome });
  const fresh = router.createRoute({ getParentRoute: () => chat, path: "new", component: ChatHome });
  const detail = (name: string) =>
    router.createRoute({ getParentRoute: () => chat, path: name, component: extra ?? (() => null) });
  const routes = router.createRouter({
    routeTree: root.addChildren([chat.addChildren([index, fresh, detail("claude/$id"), detail("codex/$id"), detail("api/$id")])]),
    history: router.createMemoryHistory({ initialEntries: [path] }),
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
  return { page, routes, errors };
}

const textarea = () => first((n) => n.nodeName === "TEXTAREA");
const sendButton = () => first((n) => (n as Element).getAttribute("data-variant") === "primary");
const attachButton = () => first((n) => n.getAttribute("title") === "attach files (or paste into the message box)");
const chips = () => all().filter((n) => n.hasAttribute("data-attachment"));
const type = async (text: string) => {
  await React.act(async () => {
    propsOf(textarea()).onChange!({ target: { value: text } });
    await new Promise((resolve) => setTimeout(resolve, 10));
  });
};
const paste = async (file: File) => {
  await React.act(async () => {
    propsOf(textarea()).onPaste!({ clipboardData: { files: [file] }, preventDefault() {} });
    await new Promise((resolve) => setTimeout(resolve, 10));
  });
};
const picture = () => new File([new Uint8Array([0x89, 0x50, 0x4e, 0x47])], "shot.png", { type: "image/png" });
const notes = () => new File(["a line"], "notes.txt", { type: "text/plain" });
const binary = () => new File([new Uint8Array([0xff, 0xfe, 0x00])], "binary.bin", { type: "application/octet-stream" });
const attachmentHint = () => first((n) => n.hasAttribute("data-attachment-hint"));

/** The tab whose label is `name`, from the backend segmented control. */
const tab = (name: string) =>
  first((n) => n.getAttribute("role") === "tab" && (n.textContent ?? "").trim() === name);

const click = async (element: Element | null) => {
  assert.ok(element, "the control is on the page");
  await React.act(async () => {
    (element as HTMLElement).click();
    await new Promise((resolve) => setTimeout(resolve, 30));
  });
};

test("the new-chat form uploads a pasted picture and file, and starts the chat with both", async (t) => {
  const sent: Sent[] = [];
  reset(sent);
  const { page, errors } = await mount("/chat/new");
  t.after(() => page.unmount());
  await until("the composer", () => !!textarea());
  assert.ok(attachButton(), "a CLI chat offers the session composer's attach control");
  assert.match(attachmentHint()?.textContent ?? "", /PNG\/JPEG\/GIF\/WebP/, "and says what a claude chat takes");

  await paste(picture());
  await paste(notes());
  await until("both uploads", () => sent.filter((s) => s.path === "/api/uploads").length === 2);
  assert.ok(
    sent.filter((s) => s.path === "/api/uploads").every((s) => s.streamClass === "blob"),
    "uploads travel on the low-priority blob stream class",
  );
  await until("both chips", () => chips().length === 2);
  assert.ok(chips().some((n) => n.getAttribute("data-attachment") === "image"), "the picture is a thumbnail");
  assert.ok(chips().some((n) => n.getAttribute("data-attachment") === "file"), "the text file is a file chip");

  await type("what is in these?");
  await until("a sendable form", () => propsOf(sendButton()).disabled === false);
  await click(sendButton());

  await until("the chat request", () => sent.some((s) => s.path === "/api/chats/new"));
  const start = sent.find((s) => s.path === "/api/chats/new")!;
  const body = start.body as Record<string, unknown>;
  assert.equal(body.backend, "claude");
  assert.equal(body.text, "what is in these?");
  assert.deepEqual(body.images, [`${UPLOADS}/shot.png`]);
  assert.deepEqual(body.files, [`${UPLOADS}/notes.txt`], "the same fields and paths a session's start carries");
  assert.deepEqual(errors, []);
});

test("a chat slow to be listed says it is still starting, holds the send, and opens once it is listed", async (t) => {
  const sent: Sent[] = [];
  reset(sent);
  setDiscoveryPatienceForTests(100);
  t.after(() => setDiscoveryPatienceForTests(null));
  const { page, routes, errors } = await mount("/chat/new");
  t.after(() => page.unmount());
  await until("the composer", () => !!textarea());
  await type("are you there?");
  await until("a sendable form", () => propsOf(sendButton()).disabled === false);
  await click(sendButton());
  await until("the chat request", () => sent.some((s) => s.path === "/api/chats/new"));

  // Started, past the patience, still not listed: said, and not as a failure.
  await until("the late word", () => !!first((n) => n.hasAttribute("data-starting-slow")));
  assert.match(
    first((n) => n.hasAttribute("data-starting-slow"))!.textContent ?? "",
    /still starting the chat — it opens here as soon as it appears · open it now/,
  );
  assert.equal(first((n) => n.getAttribute("data-signal") === "failed"), undefined, "nothing reads as a failure");
  assert.equal(propsOf(sendButton()).disabled, true, "the send stays held");
  // The same words again start nothing more.
  await type("are you there?");
  await click(sendButton());
  await React.act(async () => void propsOf(textarea()).onKeyDown?.({ key: "Enter", shiftKey: false, metaKey: false, ctrlKey: false, keyCode: 13, nativeEvent: { isComposing: false }, preventDefault() {} }));
  await new Promise((resolve) => setTimeout(resolve, 150));
  assert.equal(sent.filter((s) => s.path === "/api/chats/new").length, 1, "one start, one chat");
  assert.equal(routes.state.location.pathname, "/chat/new");

  // Listed late: it opens all the same.
  listedChats = [{ id: "chat-1", kind: "claude", model: null, title: "are you there?", updatedAt: "2026-11-30T00:00:00Z" }];
  await until("the chat's address", () => routes.state.location.pathname === "/chat/claude/chat-1");
  assert.equal(sent.filter((s) => s.path === "/api/chats/new").length, 1);
  assert.deepEqual(errors, []);
});

test("a chat slow to be listed can be opened at once from the late word", async (t) => {
  const sent: Sent[] = [];
  reset(sent);
  setDiscoveryPatienceForTests(50);
  t.after(() => setDiscoveryPatienceForTests(null));
  const { page, routes, errors } = await mount("/chat/new");
  t.after(() => page.unmount());
  await until("the composer", () => !!textarea());
  await type("open it yourself");
  await until("a sendable form", () => propsOf(sendButton()).disabled === false);
  await click(sendButton());
  await until("the late word", () => !!first((n) => n.hasAttribute("data-starting-slow")));
  const open = first((n) => n.nodeName === "BUTTON" && n.textContent === "open it now");
  await click(open ?? null);
  await until("the chat's address", () => routes.state.location.pathname === "/chat/claude/chat-1");
  assert.equal(sent.filter((s) => s.path === "/api/chats/new").length, 1);
  assert.deepEqual(errors, []);
});

test("the api backend has no attach control, ignores a paste, and says why a switch cleared the box", async (t) => {
  const sent: Sent[] = [];
  reset(sent);
  const { page, errors } = await mount("/chat/new");
  t.after(() => page.unmount());
  await until("the composer", () => !!textarea());
  await until("the backend tabs", () => !!tab("api"));

  // Attach one file, then switch: it is taken out with a note rather than
  // sent to a backend that cannot carry it.
  await paste(notes());
  await until("the upload", () => sent.some((s) => s.path === "/api/uploads"));
  await until("the chip", () => chips().length === 1);
  await click(tab("api"));
  await until("the api backend", () => !attachButton());
  assert.equal(chips().length, 0, "the attachment left with the switch");
  assert.equal(attachmentHint(), undefined, "and the claude-only note is gone with the attach controls");
  await until("the note", () => (container.textContent ?? "").includes("api chats take text only"));

  // A paste is ignored entirely: no upload, and nothing to send.
  const uploads = sent.filter((s) => s.path === "/api/uploads").length;
  await paste(picture());
  await React.act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 60));
  });
  assert.equal(sent.filter((s) => s.path === "/api/uploads").length, uploads, "no upload was started");
  assert.equal(chips().length, 0);
  assert.deepEqual(errors, []);
});

test("a binary file is sent, refused by the start, and shown in the failed style", async (t) => {
  const sent: Sent[] = [];
  reset(sent);
  const { page, errors } = await mount("/chat/new");
  t.after(() => page.unmount());
  await until("the composer", () => !!textarea());
  await paste(binary());
  await until("the upload", () => sent.some((s) => s.path === "/api/uploads"));
  await until("the chip", () => chips().length === 1);
  await type("take this");
  await until("a sendable form", () => propsOf(sendButton()).disabled === false);
  await click(sendButton());

  await until("the refusal", () => (container.textContent ?? "").includes("not a UTF-8 text file a claude chat can take"));
  const start = sent.find((s) => s.path === "/api/chats/new");
  assert.deepEqual((start?.body as Record<string, unknown>).files, [`${UPLOADS}/binary.bin`]);
  assert.ok(
    all().some((n) => n.getAttribute("data-signal") === "failed"),
    "the server's sentence is the failed notice, not a silent drop",
  );
  assert.equal(chips().length, 1, "the refused attachment is put back in the composer");
  assert.deepEqual(errors, []);
});

/** A session row the composer reads. */
function summary(source: "claude" | "codex"): SessionSummary {
  return {
    id: "chat-1", source, title: "a chat", activity: "idle", status: "idle", asking: false, attentionAt: null,
    createdAt: "2026-10-18T00:00:00Z", updatedAt: "2026-10-18T01:00:00Z", cwd: "/home/demo/.remote-hand/chats",
    filePath: "/x.jsonl", gitBranch: null, repoKey: null, resident: null, scope: "owned", server: "test",
    sizeBytes: 1, unreadCount: 0, unread: false,
  } as SessionSummary;
}

/** Everything a feed's state has, with nothing running. */
function feed(source: "claude" | "codex"): FeedState {
  return {
    account: null,
    canSend: true,
    claudeRoot: null,
    cliChoice: null,
    contextTokens: null,
    contextWindow: 200_000,
    endIndex: 0,
    hasMoreBefore: false,
    injection: null,
    items: [],
    itemsChanged: false,
    omittedItems: 0,
    questions: [],
    receipts: [],
    reset: true,
    sendBlockReason: null,
    sig: "sig",
    startIndex: 0,
    summary: summary(source),
    totalItems: 0,
    prefixFp: "",
    startFp: "",
  } as FeedState;
}

for (const source of ["claude", "codex"] as const) {
  test(`a ${source} chat's follow-up composer offers attachments`, async (t) => {
    const sent: Sent[] = [];
    reset(sent);
    const drafts = createDraftStore();
    const { page, errors } = await mount(`/chat/${source}/chat-1`, () => (
      <Composer
        source={source}
        id="chat-1"
        detail={feed(source)}
        drafts={drafts}
        subtasks={[]}
        chat
        onQueueChanged={() => undefined}
      />
    ));
    t.after(() => page.unmount());
    await until(`the ${source} chat composer`, () => !!textarea());
    assert.ok(attachButton(), "the session composer's attach control is offered in a chat");
    assert.match(attachmentHint()?.textContent ?? "", /PNG\/JPEG\/GIF\/WebP/, `a ${source} chat says what it takes`);
    assert.deepEqual(errors, []);
  });
}

test("the session composer persists ready attachments in its draft and restores them when a send is refused", async (t) => {
  const sent: Sent[] = [];
  reset(sent);
  const drafts = createDraftStore();
  const renderComposer = () => (
    <Composer
      source="claude"
      id="chat-1"
      detail={feed("claude")}
      drafts={drafts}
      subtasks={[]}
      chat
      onQueueChanged={() => undefined}
    />
  );

  // Paste an attachment and type text, then unmount and remount (simulating reload).
  const firstMount = await mount("/chat/claude/chat-1", renderComposer);
  await until("the composer", () => !!textarea());
  await paste(binary());
  await until("the upload", () => sent.some((s) => s.path === "/api/uploads"));
  await until("the chip", () => chips().length === 1);
  await type("check this file");
  await React.act(async () => {
    firstMount.page.unmount();
  });

  // Remount: both text and attachment chip come back from the persisted draft.
  const secondMount = await mount("/chat/claude/chat-1", renderComposer);
  t.after(() => secondMount.page.unmount());
  await until("restored textarea", () => !!textarea() && (textarea() as HTMLTextAreaElement).value === "check this file");
  await until("restored chip", () => chips().length === 1);

  // Send is refused by the server: both text and attachment are restored into the composer.
  await until("sendable", () => propsOf(sendButton()).disabled === false);
  await click(sendButton());
  await until("the message refusal", () => (container.textContent ?? "").includes("is not a UTF-8 text file"));
  await until("restored after refusal", () => chips().length === 1 && (textarea() as HTMLTextAreaElement).value === "check this file");
  assert.deepEqual(secondMount.errors, []);
});
