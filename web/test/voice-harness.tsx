// Shared parts of the voice input render tests: a fake device (the provider
// list and the transcription route, each answered as the test says), a
// synthetic microphone, and the real composer mounted over them. Nothing is
// recorded and nothing leaves the test.
//
// `import * as React` because the test directory is outside the tsconfig's
// `include`, so tsx compiles JSX here with the classic runtime.
import * as React from "react";
import assert from "node:assert/strict";
import { until, walk } from "./live-dom.js";
import { bootLiveTest, noopSocket } from "./live-harness.js";

type Transport = import("../src/lib/transport/types.js").Transport;
type VoiceSupport = import("../src/features/voice-input/microphone.js").VoiceSupport;
type MicrophoneSink = import("../src/features/voice-input/recorder.js").MicrophoneSink;

export const PREFS = { composerSend: "enter", sessionGrouping: "flat", transcriptStyle: "flat", fontSize: "default", language: "en" };

export const PROVIDERS = {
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

export interface Sent {
  path: string;
  wav?: Uint8Array;
  signal?: AbortSignal;
}

/** A promise the test settles. */
export function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((done) => (resolve = done));
  return { promise, resolve };
}

export async function bootVoiceTest() {
  const live = await bootLiveTest({ act: true });
  // jsdom paints nothing: the waveform's canvas has no context, and is left blank.
  Object.defineProperty(HTMLCanvasElement.prototype, "getContext", { configurable: true, value: () => null });
  const { ComposerBox, useComposerAttachments } = await import("../src/features/sessions/composer-box.js");
  const { replaceVoiceMicrophone } = await import("../src/features/voice-input/microphone.js");
  const { openLocalMachine, mountTree } = live;
  // The whole page: the recording modal is portalled out of the test's container.
  const all = () => walk(document.body);
  const first = (match: (node: Element) => boolean) => all().find(match);

  /**
   * The device: the provider list (`providers()`, read on every request, so a
   * test can change it), and a transcription answered by `answer`.
   */
  function device(sent: Sent[], answer: () => Response | Promise<Response>, providers: () => unknown | Promise<unknown> = () => PROVIDERS): Transport {
    return {
      fetch: async (request: Request) => {
        const url = new URL(request.url);
        if (url.pathname === "/api/voice/providers") return Response.json(await providers());
        if (url.pathname === "/api/prefs") return Response.json(PREFS);
        if (url.pathname === "/api/voice/transcribe" && request.method === "POST") {
          const audio = (await request.formData()).get("audio") as File;
          sent.push({ path: url.pathname, wav: new Uint8Array(await audio.arrayBuffer()), signal: request.signal });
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
    const state = { opened: 0, stopped: 0, sink: null as MicrophoneSink | null, signal: null as AbortSignal | null };
    replaceVoiceMicrophone({
      support: () => support,
      open: async (sink, signal) => {
        state.opened++;
        state.signal = signal;
        if (refuse) throw Object.assign(new Error(refuse), { name: refuse });
        state.sink = sink;
        return {
          finish: async () => undefined,
          stop() {
            state.stopped++;
            state.sink = null;
          },
        };
      },
    });
    return {
      state,
      /** `seconds` of a 220 Hz tone at 48 kHz, as the worklet hands it over. */
      speak(seconds: number) {
        const total = Math.round(48_000 * seconds);
        for (let at = 0; at < total; at += 2048) {
          const n = Math.min(2048, total - at);
          state.sink?.take(Float32Array.from({ length: n }, (_, i) => 0.3 * Math.sin((2 * Math.PI * 220 * (at + i)) / 48_000)), 48_000);
        }
      },
    };
  }

  /** A composer with its own text, as a session's or a new chat's. */
  function Composer({ initial, name, disabled = false }: { initial: string; name: string; disabled?: boolean }) {
    const attachments = useComposerAttachments();
    const [text, setText] = React.useState(initial);
    return (
      <div data-test-composer={name}>
        <ComposerBox
          attachments={attachments}
          text={text}
          onText={setText}
          placeholder="message"
          onSubmit={() => undefined}
          disabled={disabled}
          send={{ disabled: false, label: "send", busy: false }}
        />
      </div>
    );
  }

  /** The recording modal composer `name`'s button opened (portalled to the body), if one is open. */
  const dialog = (name = "a") => {
    const id = document.querySelector(`[data-test-composer="${name}"] [data-voice-button]`)?.getAttribute("aria-controls");
    return id ? document.getElementById(id) : null;
  };
  /** In composer `name`, or in its recording modal. */
  const inside = (name: string) => (n: Element) => !!n.closest?.(`[data-test-composer="${name}"]`) || !!dialog(name)?.contains(n);
  const field = (name = "a") => first((n) => n.nodeName === "TEXTAREA" && inside(name)(n)) as HTMLTextAreaElement | undefined;
  const button = (name = "a") => first((n) => n.hasAttribute("data-voice-button") && inside(name)(n)) as HTMLElement | undefined;
  /** The modal's stop button. */
  const stop = (name = "a") => first((n) => n.hasAttribute("data-voice-stop") && inside(name)(n)) as HTMLElement | undefined;
  const controls = (name = "a") => first((n) => n.hasAttribute("data-voice-state") && !!n.closest?.(`[data-test-composer="${name}"]`));
  const voiceState = (name = "a") => controls(name)?.getAttribute("data-voice-state");
  const notice = (name = "a") => first((n) => n.hasAttribute("data-voice-notice") && inside(name)(n));
  const settingsLink = (name = "a") =>
    all().find((n) => n.nodeName === "BUTTON" && inside(name)(n) && (n.textContent ?? "").includes("Settings › voice input"));

  async function press(element: Element | undefined) {
    assert.ok(element, "the control is on the page");
    await React.act(async () => {
      (element as HTMLElement).click();
      await new Promise((resolve) => setTimeout(resolve, 10));
    });
  }

  const settle = (ms = 30) => React.act(async () => void (await new Promise((resolve) => setTimeout(resolve, ms))));

  /** Mount `node` over `transport`, and wait for the device's provider list to be read. */
  async function mount(transport: Transport, node: React.ReactNode, ready = true) {
    openLocalMachine(transport);
    const page = await mountTree(node);
    if (ready) await until("the voice button", () => !!first((n) => n.hasAttribute("data-voice-ready")));
    await settle();
    return page;
  }

  /** Record `seconds` in composer `name` and stop. */
  async function record(mic: ReturnType<typeof microphone>, seconds: number, name = "a") {
    await press(button(name));
    await until("recording", () => voiceState(name) === "recording");
    await React.act(async () => mic.speak(seconds));
    await press(stop(name));
  }

  return { ...live, all, first, React, ComposerBox, device, microphone, Composer, field, button, stop, dialog, controls, voiceState, notice, settingsLink, press, settle, mount, record };
}
