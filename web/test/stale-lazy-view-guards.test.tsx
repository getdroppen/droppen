// Real-component mutation guards for operation-scoped unsaved-state
// registrations (file uploads, composer attachment uploads, and voice
// recording / transcription).
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test, { afterEach } from "node:test";
import { until } from "./live-dom.js";
import { noopSocket } from "./live-harness.js";
import { bootVoiceTest, deferred, PROVIDERS, type Sent } from "./voice-harness.js";

const voice = await bootVoiceTest();
const { UploadButton } = await import("../src/features/files/files-operations.js");
const { useComposerAttachments } = await import("../src/features/sessions/composer-box.js");
const { getUnsavedStateReasons, hasUnsavedState, resetUnsavedStateForTests } = await import(
  "../src/lib/unsaved-state.js"
);

type Transport = import("../src/lib/transport/types.js").Transport;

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
