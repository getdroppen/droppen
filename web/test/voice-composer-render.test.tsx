// Voice input in the real composer (`features/sessions/composer-box.tsx`,
// `features/voice-input/`): the microphone opens the recording modal; the
// transcript goes in at the cursor and is not sent; a failure leaves what
// was typed as it was and says why, in the modal; too short a recording is
// refused with nothing sent; Esc throws a recording away; a refused
// microphone says so; and where the page cannot record — not a
// secure page, no provider yet — the button is greyed (and points to Settings)
// and says why when pressed. The microphone is a synthetic one and the
// device a fake transport: nothing is recorded and nothing leaves the test.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import test from "node:test";
import { until, walk } from "./live-dom.js";
import { bootLiveTest, noopSocket } from "./live-harness.js";

const { openLocalMachine, mountTree } = await bootLiveTest({ act: true });
// The whole page: the recording modal is portalled out of the test's container.
const all = () => walk(document.body);
const first = (match: (node: Element) => boolean) => all().find(match);
const { ComposerBox, useComposerAttachments } = await import("../src/features/sessions/composer-box.js");
const { replaceVoiceMicrophone } = await import("../src/features/voice-input/microphone.js");
type Transport = import("../src/lib/transport/types.js").Transport;
type VoiceSupport = import("../src/features/voice-input/microphone.js").VoiceSupport;

const PREFS = { composerSend: "enter", sessionGrouping: "flat", transcriptStyle: "flat", fontSize: "default", language: "en" };

const PROVIDERS = {
  defaultId: "openai",
  providers: [
    {
      id: "openai",
      kind: "openai",
      label: "OpenAI",
      baseUrl: "https://api.openai.com/v1",
      model: "gpt-transcribe",
      hasKey: true,
      createdAt: "2026-12-01T00:00:00Z",
      updatedAt: "2026-12-01T00:00:00Z",
    },
  ],
};

interface Sent {
  path: string;
  streamClass?: string;
  wav?: Uint8Array;
  fileName?: string;
}

/** The device: the provider list, and a transcription answered as told. */
function device(sent: Sent[], answer: () => Response, providers: unknown = PROVIDERS): Transport {
  return {
    fetch: async (request: Request, options?: { class?: string }) => {
      const url = new URL(request.url);
      if (url.pathname === "/api/voice/providers") return Response.json(providers);
      if (url.pathname === "/api/prefs") return Response.json(PREFS);
      if (url.pathname === "/api/voice/transcribe" && request.method === "POST") {
        const audio = (await request.formData()).get("audio") as File;
        sent.push({ path: url.pathname, streamClass: options?.class, wav: new Uint8Array(await audio.arrayBuffer()), fileName: audio.name });
        return answer();
      }
      sent.push({ path: url.pathname });
      return Response.json({ error: "not here" }, { status: 404 });
    },
    socketUrl: async (path) => path,
    openSocket: () => noopSocket(),
  };
}

/** A microphone that opens at once (or refuses as told) and speaks when the test says. */
function microphone(support: VoiceSupport = "ok", refuse?: string) {
  const state = { opened: 0, stopped: 0, take: null as null | ((samples: Float32Array, rate: number) => void) };
  replaceVoiceMicrophone({
    support: () => support,
    open: async (sink) => {
      state.opened++;
      if (refuse) throw Object.assign(new Error(refuse), { name: refuse });
      state.take = sink.take;
      return {
        finish: async () => undefined,
        stop() {
          state.stopped++;
          state.take = null;
        },
      };
    },
  });
  return {
    state,
    speak(seconds: number) {
      const total = Math.round(48_000 * seconds);
      for (let at = 0; at < total; at += 2048) {
        const n = Math.min(2048, total - at);
        state.take?.(Float32Array.from({ length: n }, (_, i) => 0.3 * Math.sin((2 * Math.PI * 220 * (at + i)) / 48_000)), 48_000);
      }
    },
  };
}

const submitted: string[] = [];

function Harness({ initial }: { initial: string }) {
  const attachments = useComposerAttachments();
  const [text, setText] = React.useState(initial);
  return (
    <ComposerBox
      attachments={attachments}
      text={text}
      onText={setText}
      placeholder="message"
      onSubmit={() => void submitted.push(text)}
      send={{ disabled: false, label: "send", busy: false }}
    />
  );
}

const textarea = () => first((n) => n.nodeName === "TEXTAREA") as HTMLTextAreaElement | undefined;
const button = () => first((n) => n.hasAttribute("data-voice-button")) as HTMLElement | undefined;
const controls = () => first((n) => n.hasAttribute("data-voice-state"));
const notice = () => first((n) => n.hasAttribute("data-voice-notice"));
/** The recording modal's stop button. */
const stop = () => first((n) => n.hasAttribute("data-voice-stop")) as HTMLElement | undefined;
/** Greyed: dimmed as it stands, not only once disabled. */
const greyed = () => (button()?.className ?? "").split(/\s+/).includes("opacity-40");
const settingsLink = () => all().find((n) => n.nodeName === "BUTTON" && (n.textContent ?? "").includes("Settings › voice input"));

async function press(element: Element | undefined) {
  assert.ok(element, "the control is on the page");
  await React.act(async () => {
    (element as HTMLElement).click();
    await new Promise((resolve) => setTimeout(resolve, 10));
  });
}

async function mount(transport: Transport, initial: string) {
  openLocalMachine(transport);
  submitted.length = 0;
  const page = await mountTree(<Harness initial={initial} />);
  // The provider list has been read.
  await until("the voice button", () => !!first((n) => n.hasAttribute("data-voice-ready")));
  await React.act(async () => new Promise((resolve) => setTimeout(resolve, 30)));
  return page;
}

test("the transcript goes in at the cursor, over the blob stream, and is not sent", async (t) => {
  const sent: Sent[] = [];
  const mic = microphone();
  const page = await mount(device(sent, () => Response.json({ text: "the login", providerId: "openai" })), "please fix bug");
  t.after(() => page.unmount());
  assert.equal(controls()?.getAttribute("data-voice-state"), "idle");
  textarea()!.setSelectionRange(10, 10);

  await press(button());
  await until("recording", () => controls()?.getAttribute("data-voice-state") === "recording");
  assert.equal(mic.state.opened, 1);
  await React.act(async () => mic.speak(1.2));
  await press(stop());
  await until("the transcript", () => textarea()?.value === "please fix the login bug");
  assert.equal(controls()?.getAttribute("data-voice-state"), "idle");
  assert.equal(mic.state.stopped, 1, "the microphone is released");
  assert.deepEqual(submitted, [], "nothing is sent");

  assert.equal(sent.length, 1);
  assert.equal(sent[0]!.streamClass, "blob", "on the low-priority blob stream, as uploads");
  assert.equal(sent[0]!.fileName, "recording.wav");
  const view = new DataView(sent[0]!.wav!.buffer);
  assert.equal(view.getUint32(24, true), 16_000, "16 kHz");
  assert.equal(view.getUint16(22, true), 1, "mono");
  assert.equal(view.getUint32(4, true), sent[0]!.wav!.length - 8);
  assert.ok(Math.abs(view.getUint32(40, true) / 32_000 - 1.2) < 0.01, "the 1.2 s that was said");
});

test("a failure leaves the message as it was and says why, with the way to Settings", async (t) => {
  const sent: Sent[] = [];
  const mic = microphone();
  const page = await mount(
    device(sent, () => Response.json({ error: "invalid_key", detail: "Incorrect API key provided" }, { status: 502 })),
    "keep this text",
  );
  t.after(() => page.unmount());
  await press(button());
  await until("recording", () => controls()?.getAttribute("data-voice-state") === "recording");
  await React.act(async () => mic.speak(1));
  await press(stop());
  await until("the failure", () => notice()?.getAttribute("data-voice-notice") === "invalid_key");
  assert.equal(textarea()?.value, "keep this text", "what was typed is untouched");
  assert.equal(notice()?.getAttribute("role"), "alert");
  assert.match(notice()?.textContent ?? "", /refused its API key/);
  assert.match(notice()?.textContent ?? "", /Incorrect API key provided/, "the provider's own words, as the device redacted them");
  assert.ok(settingsLink(), "a way to Settings › Voice input");
  assert.deepEqual(submitted, []);

  // Closed, the button is back at rest.
  await press(first((n) => n.hasAttribute("data-voice-close")));
  assert.ok(!notice(), "no notice");
  assert.equal(controls()?.getAttribute("data-voice-state"), "idle");
});

test("too short: refused here, nothing sent, the message kept", async (t) => {
  const sent: Sent[] = [];
  const mic = microphone();
  const page = await mount(device(sent, () => Response.json({ text: "never", providerId: "openai" })), "draft");
  t.after(() => page.unmount());
  await press(button());
  await until("recording", () => controls()?.getAttribute("data-voice-state") === "recording");
  await React.act(async () => mic.speak(0.2));
  await press(stop());
  await until("the refusal", () => notice()?.getAttribute("data-voice-notice") === "too_short");
  assert.match(notice()?.textContent ?? "", /Recording too short/);
  assert.deepEqual(sent, []);
  assert.equal(textarea()?.value, "draft");
});

test("Esc throws a recording away", async (t) => {
  const sent: Sent[] = [];
  const mic = microphone();
  const page = await mount(device(sent, () => Response.json({ text: "never", providerId: "openai" })), "");
  t.after(() => page.unmount());
  await press(button());
  await until("recording", () => controls()?.getAttribute("data-voice-state") === "recording");
  await React.act(async () => mic.speak(1));
  await React.act(async () => {
    window.dispatchEvent(new window.KeyboardEvent("keydown", { key: "Escape" }));
    await new Promise((resolve) => setTimeout(resolve, 10));
  });
  assert.equal(controls()?.getAttribute("data-voice-state"), "idle");
  assert.equal(mic.state.stopped, 1);
  assert.deepEqual(sent, []);
  assert.equal(textarea()?.value, "");
});

test("a refused microphone shows the struck-through microphone and says how to allow it", async (t) => {
  microphone("ok", "NotAllowedError");
  const page = await mount(device([], () => Response.json({ text: "never", providerId: "openai" })), "");
  t.after(() => page.unmount());
  await press(button());
  await until("the refusal", () => controls()?.getAttribute("data-voice-state") === "denied");
  assert.equal(notice()?.getAttribute("data-voice-notice"), "denied");
  assert.match(notice()?.textContent ?? "", /Microphone access is blocked/);
});

test("on an insecure page the button is greyed, records nothing, and says why when pressed", async (t) => {
  const mic = microphone("insecure");
  const page = await mount(device([], () => Response.json({ text: "never", providerId: "openai" })), "typed");
  t.after(() => page.unmount());
  assert.equal(controls()?.getAttribute("data-voice-state"), "unavailable-insecure");
  assert.equal(button()?.getAttribute("aria-disabled"), "true");
  assert.ok(!button()?.hasAttribute("aria-haspopup"), "it opens nothing here");
  assert.ok(greyed(), "greyed");
  assert.ok(!notice(), "nothing said until asked");
  await press(button());
  assert.equal(notice()?.getAttribute("data-voice-notice"), "insecure");
  assert.match(notice()?.textContent ?? "", /needs a secure page/);
  assert.equal(mic.state.opened, 0, "the microphone is never asked for");
  await press(button());
  assert.ok(!notice(), "pressed again, the reason goes away");
  assert.equal(textarea()?.value, "typed");
});

test("with no provider yet the button points to Settings › Voice input", async (t) => {
  const mic = microphone();
  const page = await mount(device([], () => Response.json({ text: "never", providerId: "openai" }), { providers: [] }), "");
  t.after(() => page.unmount());
  await until("the provider list", () => controls()?.getAttribute("data-voice-state") === "unavailable-no_provider");
  assert.ok(greyed(), "greyed, as wherever it cannot record; pressing it still leads to Settings");
  assert.equal(button()?.getAttribute("aria-label"), "voice input unavailable");
  await press(button());
  assert.equal(notice()?.getAttribute("data-voice-notice"), "no_provider");
  assert.match(notice()?.textContent ?? "", /No voice provider yet: add one first\./);
  assert.ok(settingsLink());
  assert.equal(mic.state.opened, 0);
});

test("a device too old for voice input says to update it", async (t) => {
  microphone();
  const old: Transport = {
    ...device([], () => Response.json({})),
    fetch: async () => Response.json({ error: "not here" }, { status: 404 }),
  };
  const page = await mount(old, "");
  t.after(() => page.unmount());
  await until("the old device", () => controls()?.getAttribute("data-voice-state") === "unavailable-old_device");
  await press(button());
  assert.match(notice()?.textContent ?? "", /update Droppen on the device/);
});
