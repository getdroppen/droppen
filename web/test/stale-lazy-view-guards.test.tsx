// Real-component mutation guards for operation-scoped unsaved-state
// registrations (file uploads, composer attachment uploads, and voice
// recording / transcription).
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test, { afterEach } from "node:test";
import { propsOf, until } from "./live-dom.js";
import { noopSocket } from "./live-harness.js";
import { bootVoiceTest, deferred, PROVIDERS, type Sent } from "./voice-harness.js";

const voice = await bootVoiceTest();
const { UploadButton } = await import("../src/features/files/files-operations.js");
const { useComposerAttachments } = await import("../src/features/sessions/composer-box.js");
const { useCreateConversation } = await import("../src/features/sessions/use-create-conversation.js");
const { QuestionCard } = await import("../src/features/sessions/question-card.js");
const { Composer } = await import("../src/features/sessions/composer.js");
const { createDraftStore } = await import("../src/features/sessions/stream-draft.js");
const { snapshotOf } = await import("../src/features/sessions/session-feed-pool.js");
const { getUnsavedStateReasons, hasUnsavedState, resetUnsavedStateForTests } = await import(
  "../src/lib/unsaved-state.js"
);

type Transport = import("../src/lib/transport/types.js").Transport;
type SessionQuestion = import("../src/features/sessions/session-questions.js").SessionQuestion;
type SessionSummary = import("../src/api/schema.js").components["schemas"]["SessionSummary"];
type TranscriptItem = import("../src/api/schema.js").components["schemas"]["TranscriptItem"];

afterEach(() => {
  resetUnsavedStateForTests();
});

test("UploadButton keeps upload registered past component unmount and releases on settle", async (t) => {
  const uploadDeferred = deferred<Response>();
  const transport: Transport = {
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      if (url.pathname === "/api/fs/upload" && request.method === "POST") {
        return uploadDeferred.promise;
      }
      return Response.json({});
    },
    socketUrl: async (path) => path,
    openSocket: () => noopSocket(),
  };

  let setShow!: (next: boolean) => void;
  function Host() {
    const [show, setShowState] = React.useState(true);
    setShow = setShowState;
    return show ? <UploadButton dir="/tmp" /> : null;
  }

  voice.openLocalMachine(transport);
  const page = await React.act(async () => voice.mountTree(<Host />, { withRouter: false }));
  t.after(async () => {
    await React.act(async () => page.unmount());
  });

  const input = document.querySelector<HTMLInputElement>('input[type="file"]');
  assert.ok(input, "UploadButton file input must exist");
  const file = new File(["hello"], "report.txt", { type: "text/plain" });
  Object.defineProperty(input, "files", { configurable: true, value: [file] });

  await React.act(async () => {
    input.dispatchEvent(new window.Event("change", { bubbles: true }));
    await new Promise((r) => setTimeout(r, 15));
  });

  assert.equal(hasUnsavedState(), true, "in-flight upload must register unsaved state");
  assert.ok(getUnsavedStateReasons().includes("upload"));

  // Navigate away / unmount UploadButton while the upload is still in flight.
  await React.act(async () => setShow(false));
  assert.equal(document.querySelector('input[type="file"]'), null, "UploadButton must be unmounted");
  assert.equal(
    hasUnsavedState({ includeRecentUnmount: true, now: Date.now() + 60_000 }),
    true,
    "operation-scoped upload guard must survive component unmount past the 3s latch",
  );

  // Settle upload and verify finally() releases the registration cleanly.
  uploadDeferred.resolve(Response.json({ ok: true }));
  await until(
    "upload guard released",
    () => !hasUnsavedState({ includeRecentUnmount: true, now: Date.now() + 60_000 }),
  );
  assert.equal(hasUnsavedState({ includeRecentUnmount: true, now: Date.now() + 60_000 }), false);
});

test("useComposerAttachments upload keeps unsaved state across unmount and releases in finally", async (t) => {
  const uploadDeferred = deferred<Response>();
  const transport: Transport = {
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      if (url.pathname === "/api/uploads" && request.method === "POST") {
        return uploadDeferred.promise;
      }
      return Response.json({});
    },
    socketUrl: async (path) => path,
    openSocket: () => noopSocket(),
  };

  let triggerAdd: ((files: File[]) => void) | null = null;
  let setShow!: (next: boolean) => void;
  function AttachmentRunner() {
    const { addFiles } = useComposerAttachments();
    triggerAdd = addFiles;
    return <div data-testid="att-runner" />;
  }
  function Host() {
    const [show, setShowState] = React.useState(true);
    setShow = setShowState;
    return show ? <AttachmentRunner /> : null;
  }

  voice.openLocalMachine(transport);
  const page = await React.act(async () => voice.mountTree(<Host />, { withRouter: false }));
  t.after(async () => {
    await React.act(async () => page.unmount());
  });
  await until("AttachmentRunner mounted", () => triggerAdd !== null);

  await React.act(async () => {
    triggerAdd!([new File(["payload"], "notes.txt", { type: "text/plain" })]);
    await new Promise((r) => setTimeout(r, 15));
  });

  assert.equal(hasUnsavedState(), true);
  assert.ok(getUnsavedStateReasons().includes("upload"));

  // Unmount composer while attachment upload is still running.
  await React.act(async () => setShow(false));
  assert.equal(
    hasUnsavedState({ includeRecentUnmount: true, now: Date.now() + 60_000 }),
    true,
    "in-flight attachment upload must remain registered after unmount",
  );

  uploadDeferred.resolve(Response.json({ path: "/tmp/notes.txt" }));
  await until(
    "attachment upload guard released",
    () => !hasUnsavedState({ includeRecentUnmount: true, now: Date.now() + 60_000 }),
  );
  assert.equal(hasUnsavedState({ includeRecentUnmount: true, now: Date.now() + 60_000 }), false);
});

test("useVoiceInput + VoiceModal register voice-recording and voice-transcribing states and DOM markers", async (t) => {
  const sent: Sent[] = [];
  const transcribeDeferred = deferred<Response>();
  const mic = voice.microphone();
  const transport = voice.device(sent, () => transcribeDeferred.promise, () => PROVIDERS);

  // Use empty initial draft so unsaved-state checks reflect only voice activity.
  const page = await voice.mount(transport, <voice.Composer name="a" initial="" />);
  t.after(async () => {
    await React.act(async () => page.unmount());
  });

  assert.equal(hasUnsavedState(), false, "idle voice composer with empty draft has no unsaved state");

  // 1. Recording state: registry + data-voice-recording="true" on modal.
  await voice.press(voice.button());
  await until("recording", () => voice.voiceState() === "recording");
  assert.ok(
    getUnsavedStateReasons().includes("voice-recording"),
    `expected voice-recording in reasons, got ${JSON.stringify(getUnsavedStateReasons())}`,
  );
  assert.equal(
    document.querySelector("[data-voice-dialog]")?.getAttribute("data-voice-recording"),
    "true",
    'VoiceModal must expose data-voice-recording="true" while recording',
  );

  // 2. Transcribing state: registry + data-voice-transcribing="true" on modal.
  await React.act(async () => mic.speak(1));
  await voice.press(voice.stop());
  await until("transcribing", () => voice.voiceState() === "transcribing");
  assert.ok(
    getUnsavedStateReasons().includes("voice-transcribing"),
    `expected voice-transcribing in reasons, got ${JSON.stringify(getUnsavedStateReasons())}`,
  );
  assert.equal(
    document.querySelector("[data-voice-dialog]")?.getAttribute("data-voice-transcribing"),
    "true",
    'VoiceModal must expose data-voice-transcribing="true" while transcribing',
  );

  // 3. Once transcription finishes, voice-recording and voice-transcribing release.
  transcribeDeferred.resolve(Response.json({ text: "", providerId: "openai" }));
  await until(
    "voice guards released",
    () => !getUnsavedStateReasons().includes("voice-recording") && !getUnsavedStateReasons().includes("voice-transcribing"),
  );
  assert.equal(getUnsavedStateReasons().includes("voice-recording"), false);
  assert.equal(getUnsavedStateReasons().includes("voice-transcribing"), false);
});

test("useCreateConversation keeps new-session-draft registered past unmount and releases in finally", async (t) => {
  const createDeferred = deferred<Response>();
  let posted = false;
  const transport: Transport = {
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      if (url.pathname === "/api/sessions/new" && request.method === "POST") {
        posted = true;
        return createDeferred.promise;
      }
      return Response.json([]);
    },
    socketUrl: async (path) => path,
    openSocket: () => noopSocket(),
  };

  let triggerStart: (() => void) | null = null;
  let setShow!: (next: boolean) => void;
  function Runner() {
    const conv = useCreateConversation(
      { kind: "session", source: "claude", cwd: "/tmp", text: "hello" },
      () => undefined,
    );
    triggerStart = () => conv.mutate();
    return <div data-testid="create-runner" />;
  }
  function Host() {
    const [show, setShowState] = React.useState(true);
    setShow = setShowState;
    return show ? <Runner /> : null;
  }

  voice.openLocalMachine(transport);
  const page = await React.act(async () => voice.mountTree(<Host />));
  t.after(async () => {
    await React.act(async () => page.unmount());
  });
  await until("create runner mounted", () => triggerStart !== null);

  await React.act(async () => {
    triggerStart!();
    await new Promise((r) => setTimeout(r, 15));
  });
  await until("POST /api/sessions/new sent", () => posted);

  // Unmount host while POST /api/sessions/new is still in flight.
  await React.act(async () => setShow(false));
  assert.equal(
    hasUnsavedState({ includeRecentUnmount: true, now: Date.now() + 60_000 }),
    true,
    "in-flight conversation creation must remain registered after unmount past 3s latch",
  );
  assert.ok(getUnsavedStateReasons({ includeRecentUnmount: true, now: Date.now() + 60_000 }).includes("new-session-draft"));

  createDeferred.resolve(Response.json({ id: "sess-created-1" }));
  await until(
    "conversation creation guard released",
    () => !hasUnsavedState({ includeRecentUnmount: true, now: Date.now() + 60_000 }),
  );
  assert.equal(hasUnsavedState({ includeRecentUnmount: true, now: Date.now() + 60_000 }), false);
});

test("QuestionCard keeps question-draft registered past unmount while answer POST is in flight and releases on settle", async (t) => {
  const answerDeferred = deferred<Response>();
  let posted = false;
  const record: SessionQuestion = {
    requestId: "req-1",
    toolUseId: "toolu_1",
    questions: [
      {
        question: "Which colour?",
        header: "Colour",
        multiSelect: false,
        options: [
          { label: "Red", description: null },
          { label: "Blue", description: null },
        ],
      },
    ],
    state: "pending",
    answers: null,
    response: null,
    answeredBy: null,
    answeredAt: null,
    createdAt: "2026-10-10T09:00:00Z",
  };
  const item = { kind: "tool_use", toolUseId: "toolu_1", name: "AskUserQuestion" } as unknown as TranscriptItem;

  const transport: Transport = {
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      if (url.pathname === "/api/sessions/claude/s1/questions/req-1/answer" && request.method === "POST") {
        posted = true;
        return answerDeferred.promise;
      }
      return Response.json({});
    },
    socketUrl: async (path) => path,
    openSocket: () => noopSocket(),
  };

  let setShow!: (next: boolean) => void;
  function Host() {
    const [show, setShowState] = React.useState(true);
    setShow = setShowState;
    return show ? <QuestionCard item={item} record={record} session={{ source: "claude", id: "s1" }} /> : null;
  }

  voice.openLocalMachine(transport);
  const page = await React.act(async () => voice.mountTree(<Host />, { withRouter: false }));
  t.after(async () => {
    await React.act(async () => page.unmount());
  });

  const redBtn = [...document.querySelectorAll("button")].find((b) => b.textContent?.includes("Red"));
  assert.ok(redBtn, "option button must render");
  await React.act(async () => {
    redBtn.click();
    await new Promise((r) => setTimeout(r, 15));
  });
  await until("question answer POST sent", () => posted);

  // Unmount QuestionCard while answer POST is still in flight.
  await React.act(async () => setShow(false));
  assert.equal(
    hasUnsavedState({ includeRecentUnmount: true, now: Date.now() + 60_000 }),
    true,
    "in-flight question answer must remain registered after unmount past 3s latch",
  );
  assert.ok(getUnsavedStateReasons({ includeRecentUnmount: true, now: Date.now() + 60_000 }).includes("question-draft"));

  answerDeferred.resolve(Response.json({ question: { ...record, state: "answered" } }));
  await until(
    "question answer guard released",
    () => !hasUnsavedState({ includeRecentUnmount: true, now: Date.now() + 60_000 }),
  );
  assert.equal(hasUnsavedState({ includeRecentUnmount: true, now: Date.now() + 60_000 }), false);
});

test("Composer send keeps session-draft registered past unmount while message POST is in flight and releases on settle", async (t) => {
  const sendDeferred = deferred<Response>();
  let posted = false;
  const transport: Transport = {
    fetch: async (request: Request) => {
      const url = new URL(request.url);
      if (url.pathname === "/api/sessions/claude/s-send/message" && request.method === "POST") {
        posted = true;
        return sendDeferred.promise;
      }
      if (url.pathname === "/api/models") {
        return Response.json({ models: [{ id: "sonnet", label: null, efforts: ["low", "high"], defaultEffort: "high" }], source: "cache" });
      }
      if (url.pathname === "/api/prefs") {
        return Response.json({ composerSend: "enter", sessionGrouping: "flat", transcriptStyle: "flat", fontSize: "default", language: "en" });
      }
      if (url.pathname === "/api/composer-prefs") return Response.json({ defaults: {}, sessions: {} });
      if (url.pathname === "/api/voice/providers") return Response.json({ providers: [], defaultId: null });
      if (url.pathname === "/api/accounts") return Response.json({ accounts: [], defaultAccountId: null, defaultCodexAccountId: null });
      if (url.pathname === "/api/stats/quota") return Response.json({ accounts: [], claude: null, codex: null });
      return Response.json({ error: "not here" }, { status: 404 });
    },
    socketUrl: async (path) => path,
    openSocket: () => noopSocket(),
  };

  const row = {
    id: "s-send",
    source: "claude",
    title: "Test",
    activity: "idle",
    status: "idle",
    asking: false,
    attentionAt: null,
    createdAt: "2026-10-10T09:00:00Z",
    updatedAt: "2026-10-10T09:00:00Z",
    cwd: "/tmp",
    filePath: "/x.jsonl",
    gitBranch: null,
    repoKey: null,
    resident: null,
    scope: "owned",
    server: "test",
    sizeBytes: 1,
    unreadCount: 0,
    unread: false,
  } as SessionSummary;
  const detail = snapshotOf({
    type: "snapshot",
    sig: "sig-1",
    summary: row,
    canSend: true,
    sendBlockReason: null,
    cliChoice: null,
    injection: null,
    contextTokens: null,
    contextWindow: null,
    claudeRoot: "managed",
    account: null,
    rotation: null,
    receipts: [],
    questions: [],
    items: [],
    startIndex: 0,
    totalItems: 0,
  })!;

  const drafts = createDraftStore();
  let setShow!: (next: boolean) => void;
  function Host() {
    const [show, setShowState] = React.useState(true);
    setShow = setShowState;
    return show ? (
      <Composer
        source="claude"
        id="s-send"
        detail={detail}
        drafts={drafts}
        subtasks={[]}
        onQueueChanged={() => undefined}
      />
    ) : null;
  }

  voice.openLocalMachine(transport);
  const page = await React.act(async () => voice.mountTree(<Host />));
  t.after(async () => {
    await React.act(async () => page.unmount());
  });

  await until("composer textarea mounted", () => !!document.querySelector("textarea"));
  const ta = document.querySelector("textarea")!;
  await React.act(async () => {
    propsOf(ta).onChange!({ target: { value: "ship it" } });
    await new Promise((r) => setTimeout(r, 15));
  });
  await React.act(async () => {
    propsOf(ta).onKeyDown!({
      key: "Enter",
      shiftKey: false,
      metaKey: false,
      ctrlKey: false,
      keyCode: 13,
      nativeEvent: { isComposing: false },
      preventDefault() {},
    });
    await new Promise((r) => setTimeout(r, 20));
  });
  await until("POST /api/sessions/claude/s-send/message sent", () => posted);

  // Unmount Composer while message POST is still in flight.
  await React.act(async () => setShow(false));
  assert.equal(document.querySelector("textarea"), null, "Composer must be unmounted");
  assert.equal(
    hasUnsavedState({ includeRecentUnmount: true, now: Date.now() + 60_000 }),
    true,
    "in-flight composer send must remain registered after unmount past 3s latch",
  );
  assert.ok(getUnsavedStateReasons({ includeRecentUnmount: true, now: Date.now() + 60_000 }).includes("session-draft"));

  sendDeferred.resolve(Response.json({ ok: true }));
  await until(
    "composer send guard released",
    () => !hasUnsavedState({ includeRecentUnmount: true, now: Date.now() + 60_000 }),
  );
  assert.equal(hasUnsavedState({ includeRecentUnmount: true, now: Date.now() + 60_000 }), false);
});
