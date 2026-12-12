/*
 * The page's microphone. A browser offers one only to a secure page (https,
 * or the device's own address: 127.0.0.1, localhost); on a plain http address
 * on the local network there is none, and voice input says so instead of
 * offering a button that cannot work. Audio is taken by an audio worklet
 * (`capture.worklet.ts`), on the audio thread, and handed here in pieces.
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

/** What the capture worklet posts: a piece of samples, or that its last piece has been sent. */
type CaptureMessage = { samples: Float32Array; rate: number } | { flushed: true };

/** Thrown when the recording is thrown away while the microphone opens. */
function abortError(): DOMException {
  return new DOMException("The recording was cancelled", "AbortError");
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
    // Loaded when first needed: the module is a file of its own.
    const { default: workletUrl } = await import("./capture.worklet.ts?worker&url");
    await context.audioWorklet.addModule(workletUrl);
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
}

let active: VoiceMicrophone = { support: browserVoiceSupport, open: openBrowserMicrophone };

export function voiceMicrophone(): VoiceMicrophone {
  return active;
}

/** Put a synthetic microphone in the browser's place: the preview's, which has no real one. */
export function replaceVoiceMicrophone(microphone: VoiceMicrophone): void {
  active = microphone;
}
