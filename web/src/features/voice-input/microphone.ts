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

export const openBrowserMicrophone: OpenMicrophone = (take, ended) => {
  // Made at once, inside the press: Safari lets audio start only from the
  // reader's gesture, and a context made after an await is too late.
  const context = new AudioContext({ latencyHint: "interactive" });
  void context.resume().catch(() => undefined);
  const opening = (async (): Promise<Microphone> => {
    const stream = await navigator.mediaDevices.getUserMedia({
      audio: { channelCount: 1, echoCancellation: true, noiseSuppression: true, autoGainControl: true },
    });
    const tracks = stream.getAudioTracks();
    try {
      // Loaded when first needed: the module is a file of its own.
      const { default: workletUrl } = await import("./capture.worklet.ts?worker&url");
      await context.audioWorklet.addModule(workletUrl);
      const source = context.createMediaStreamSource(stream);
      const node = new AudioWorkletNode(context, CAPTURE, { numberOfInputs: 1, numberOfOutputs: 1, outputChannelCount: [1] });
      node.port.onmessage = (event: MessageEvent<{ samples: Float32Array; rate: number }>) => take(event.data.samples, event.data.rate);
      source.connect(node);
      // Silent, but connected, so the audio thread keeps running the node.
      node.connect(context.destination);
      for (const track of tracks) track.addEventListener("ended", ended, { once: true });
      // Not awaited: a browser holds the promise until it allows audio.
      void context.resume().catch(() => undefined);
      return {
        stop() {
          node.port.onmessage = null;
          for (const track of tracks) track.removeEventListener("ended", ended);
          source.disconnect();
          node.disconnect();
          for (const track of stream.getTracks()) track.stop();
          void context.close().catch(() => undefined);
        },
      };
    } catch (error) {
      for (const track of stream.getTracks()) track.stop();
      throw error;
    }
  })();
  return opening.catch((error: unknown) => {
    void context.close().catch(() => undefined);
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
