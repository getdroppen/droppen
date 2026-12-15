/*
 * The page's microphone. A browser offers one only to a secure page (https,
 * or the device's own address: 127.0.0.1, localhost); on a plain http address
 * on the local network there is none, and voice input says so instead of
 * offering a button that cannot work. Audio is taken by an audio worklet
 * (`capture.worklet.ts`), on the audio thread, and handed here in pieces.
 *
 * The worklet is a file of its own, fetched when a recording opens. It is
 * fetched ahead too, as soon as voice input is offered ({@link
 * prefetchCaptureWorklet}), so a press later can take it from the browser's
 * cache rather than from a device that may be restarting for an update.
 * Chromium's `addModule` does; WebKit's fetches it again all the same. So a
 * load that fails is tried once more after a moment, under an address of its
 * own: Chromium keeps a failed load for the address on that audio context.
 * When it still cannot be had, the recording fails as the recorder not
 * loading ({@link CaptureLoadError}), not as the microphone.
 *
 * The preview has no microphone and puts a synthetic one in its place
 * (`replaceVoiceMicrophone`); nothing else does.
 */
import type { Microphone, OpenMicrophone } from "./recorder";

/** Whether this page can record: yes; not on an insecure page; or not in this browser at all. */
export type VoiceSupport = "ok" | "insecure" | "unsupported";

export function browserVoiceSupport(): VoiceSupport {
  if (typeof window === "undefined") return "unsupported";
  if (window.isSecureContext === false) return "insecure";
  if (typeof navigator.mediaDevices?.getUserMedia !== "function" || typeof AudioWorkletNode === "undefined") return "unsupported";
  return "ok";
}

/** The worklet's name, as `capture.worklet.ts` registers it. */
const CAPTURE = "droppen-voice-capture";
/** How long a stop waits for the audio thread's last piece. */
const FLUSH_WAIT_MS = 300;
/** How long a worklet that would not load waits before it is asked for once more. */
export const WORKLET_RETRY_MS = 1_500;

/** What the capture worklet posts: a piece of samples, or that its last piece has been sent. */
type CaptureMessage = { samples: Float32Array; rate: number } | { flushed: true };

/** Thrown when the recording is thrown away while the microphone opens. */
function abortError(): DOMException {
  return new DOMException("The recording was cancelled", "AbortError");
}

/** The capture worklet could not be loaded: its file was not fetched (the connection, or a device restarting). The microphone is not at fault. */
export class CaptureLoadError extends Error {
  constructor(cause: unknown) {
    super("The capture worklet could not be loaded", { cause });
    this.name = "CaptureLoadError";
  }
}

/** The worklet's address: its import is a small file of its own, loaded once; one that failed is tried again. */
let workletAddress: Promise<string> | null = null;
function captureWorkletUrl(): Promise<string> {
  workletAddress ??= import("./capture.worklet.ts?worker&url").then(
    (module) => module.default,
    (error: unknown) => {
      workletAddress = null;
      throw error;
    },
  );
  return workletAddress;
}

let prefetched: Promise<void> | null = null;

/**
 * Fetch the capture worklet before a recording needs it: its address, and the
 * file itself into the browser's cache (and the service worker's), where
 * `addModule` finds it. Quiet when it fails; the next call, or the press,
 * tries again.
 */
export function prefetchCaptureWorklet(): Promise<void> {
  prefetched ??= captureWorkletUrl()
    .then((url) => fetch(url, { credentials: "same-origin" }))
    .then(async (response) => {
      if (!response.ok) throw new Error(`capture worklet: ${response.status}`);
      await response.arrayBuffer();
    })
    .catch(() => {
      prefetched = null;
    });
  return prefetched;
}

/**
 * The capture worklet added to `context`: asked for once more after {@link
 * WORKLET_RETRY_MS} when it fails, as a device restarting for an update is
 * back within seconds. A recording thrown away meanwhile stops the wait.
 */
async function addCaptureWorklet(context: AudioContext, signal: AbortSignal): Promise<void> {
  let failure: unknown;
  for (const again of [false, true]) {
    if (again) {
      await new Promise<void>((resolve) => {
        const done = () => {
          clearTimeout(timer);
          signal.removeEventListener("abort", done);
          resolve();
        };
        const timer = setTimeout(done, WORKLET_RETRY_MS);
        signal.addEventListener("abort", done, { once: true });
      });
      if (signal.aborted) throw abortError();
    }
    try {
      const url = await captureWorkletUrl();
      await context.audioWorklet.addModule(again ? `${url}${url.includes("?") ? "&" : "?"}retry` : url);
      return;
    } catch (error) {
      if (signal.aborted) throw abortError();
      failure = error;
    }
  }
  throw new CaptureLoadError(failure);
}

export const openBrowserMicrophone: OpenMicrophone = (sink, signal) => {
  // Made at once, inside the press: Safari lets audio start only from the
  // reader's gesture, and a context made after an await is too late.
  const context = new AudioContext({ latencyHint: "interactive" });
  void context.resume().catch(() => undefined);
  let stream: MediaStream | null = null;
  let closed = false;
  /** Everything let go: the tracks (a stream granted later included) and the context. Safe to call more than once. */
  const close = () => {
    for (const track of stream?.getTracks() ?? []) track.stop();
    if (closed) return;
    closed = true;
    void context.close().catch(() => undefined);
  };
  // A cancel while the microphone opens lets go at once, whatever step it is at.
  const onAbort = () => close();
  signal.addEventListener("abort", onAbort, { once: true });
  const opening = (async (): Promise<Microphone> => {
    const granted = await navigator.mediaDevices.getUserMedia({
      audio: { channelCount: 1, echoCancellation: true, noiseSuppression: true, autoGainControl: true },
    });
    stream = granted;
    // A stream granted after the cancel is stopped as it arrives.
    if (signal.aborted) {
      close();
      throw abortError();
    }
    const tracks = granted.getAudioTracks();
    // Watched from the start: a track that ends while the worklet loads is a
    // microphone that is gone, not one that is recording.
    let endedEarly = false;
    const onEndedEarly = () => {
      endedEarly = true;
    };
    for (const track of tracks) track.addEventListener("ended", onEndedEarly, { once: true });
    await addCaptureWorklet(context, signal);
    if (signal.aborted) throw abortError();
    for (const track of tracks) track.removeEventListener("ended", onEndedEarly);
    if (endedEarly || tracks.length === 0 || tracks.some((track) => track.readyState === "ended")) {
      throw new DOMException("The microphone stopped before recording began", "NotReadableError");
    }
    const source = context.createMediaStreamSource(granted);
    const node = new AudioWorkletNode(context, CAPTURE, { numberOfInputs: 1, numberOfOutputs: 1, outputChannelCount: [1] });
    let flushed: (() => void) | null = null;
    node.port.onmessage = (event: MessageEvent<CaptureMessage>) => {
      const message = event.data;
      if ("samples" in message) sink.take(message.samples, message.rate);
      else flushed?.();
    };
    // The audio thread failed: the recording is broken, not ended.
    node.onprocessorerror = () => sink.failed();
    source.connect(node);
    // Silent, but connected, so the audio thread keeps running the node.
    node.connect(context.destination);
    const onEnded = () => sink.ended();
    for (const track of tracks) track.addEventListener("ended", onEnded, { once: true });
    signal.removeEventListener("abort", onAbort);
    // Not awaited: a browser holds the promise until it allows audio.
    void context.resume().catch(() => undefined);
    return {
      finish: () =>
        new Promise<void>((resolve) => {
          if (closed) {
            resolve();
            return;
          }
          const timer = setTimeout(resolve, FLUSH_WAIT_MS);
          flushed = () => {
            clearTimeout(timer);
            flushed = null;
            resolve();
          };
          node.port.postMessage({ flush: true });
        }),
      stop() {
        node.port.onmessage = null;
        node.onprocessorerror = null;
        flushed?.();
        for (const track of tracks) track.removeEventListener("ended", onEnded);
        source.disconnect();
        node.disconnect();
        close();
      },
    };
  })();
  return opening.catch((error: unknown) => {
    signal.removeEventListener("abort", onAbort);
    close();
    throw error;
  });
};

/** The microphone voice input uses, and whether the page can have one. */
export interface VoiceMicrophone {
  support(): VoiceSupport;
  open: OpenMicrophone;
  /** Get ready ahead of a press, once voice input is offered: the browser's fetches its worklet. */
  prepare?(): void;
}

let active: VoiceMicrophone = {
  support: browserVoiceSupport,
  open: openBrowserMicrophone,
  prepare: () => void prefetchCaptureWorklet(),
};

export function voiceMicrophone(): VoiceMicrophone {
  return active;
}

/** Put a synthetic microphone in the browser's place: the preview's, which has no real one. */
export function replaceVoiceMicrophone(microphone: VoiceMicrophone): void {
  active = microphone;
}
