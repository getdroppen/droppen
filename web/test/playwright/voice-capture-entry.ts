/**
 * Test-only page for voice input's real capture path
 * (`e2e/preview-tests/voice-input.spec.ts`, `voice-capture.spec.ts` and
 * `voice-capture-lifecycle.spec.ts`): the browser's own microphone
 * (`openBrowserMicrophone`: `getUserMedia`, the audio worklet, its
 * same-origin module) through the recorder to the WAV file it would send.
 * Nothing is sent: the file is kept on `window.__voiceCapture` for the spec
 * to read. The browser's microphone is its fake device (Chromium's
 * `--use-fake-device-for-media-stream`), which plays a beep.
 *
 * `?microphone=synthetic` hands the page a 440 Hz tone instead (an
 * oscillator's `MediaStream`), for browsers without a fake capture device:
 * everything after `getUserMedia` is still the real path. Its tracks are
 * kept on `window.__voiceTracks`, so a spec can see they were stopped, and
 * `?grantDelay=<ms>` grants it that much later, as a permission prompt would.
 * Its tracks all stopped, the tone and its own audio context stop too, as a
 * real microphone goes off (the contexts on `window.__voiceSources`).
 *
 * `#record` and `#stop` are pressed by the spec, so the microphone is asked
 * for inside a click, as the composer's button does; `#cancel` is Esc or ×,
 * and `#dispose` the composer going. `#prefetch` fetches the worklet ahead,
 * as the composer does once its button is offered; `window.__voicePrefetched`
 * is set when that is done (fetched or not).
 *
 * Served by `pnpm dev:preview` at `/test/playwright/voice-capture.html`;
 * in neither the production nor the preview build.
 */
import { openBrowserMicrophone, prefetchCaptureWorklet } from "@/features/voice-input/microphone";
import { VoiceRecorder, type VoiceState } from "@/features/voice-input/recorder";

interface VoiceCapture {
  states: VoiceState["kind"][];
  wav: number[] | null;
  inserted: string[];
  failure: string | null;
}

const params = new URLSearchParams(location.search);
const tracks: MediaStreamTrack[] = [];
(window as unknown as { __voiceTracks: MediaStreamTrack[] }).__voiceTracks = tracks;
const sources: AudioContext[] = [];
(window as unknown as { __voiceSources: AudioContext[] }).__voiceSources = sources;
if (params.get("microphone") === "synthetic") {
  const grantDelay = Number(params.get("grantDelay") ?? 0);
  const getUserMedia = async (): Promise<MediaStream> => {
    const context = new AudioContext();
    sources.push(context);
    const tone = context.createOscillator();
    tone.frequency.value = 440;
    const level = context.createGain();
    level.gain.value = 0.3;
    const out = context.createMediaStreamDestination();
    tone.connect(level).connect(out);
    tone.start();
    void context.resume();
    let playing = true;
    for (const track of out.stream.getTracks()) {
      const stop = track.stop.bind(track);
      track.stop = () => {
        stop();
        if (!playing || out.stream.getTracks().some((each) => each.readyState !== "ended")) return;
        playing = false;
        tone.stop();
        void context.close();
      };
    }
    if (grantDelay > 0) await new Promise((resolve) => setTimeout(resolve, grantDelay));
    tracks.push(...out.stream.getTracks());
    return out.stream;
  };
  Object.defineProperty(navigator, "mediaDevices", { value: { getUserMedia }, configurable: true });
}

const capture: VoiceCapture = { states: [], wav: null, inserted: [], failure: null };
(window as unknown as { __voiceCapture: VoiceCapture }).__voiceCapture = capture;

const recorder = new VoiceRecorder({
  open: openBrowserMicrophone,
  transcribe: async (wav) => {
    capture.wav = Array.from(wav);
    return "captured";
  },
  insert: (text) => void capture.inserted.push(text),
  onChange: (state) => {
    capture.states.push(state.kind);
    if (state.kind === "error") capture.failure = state.failure.code;
    if (state.kind === "denied") capture.failure = "denied";
  },
});

document.getElementById("prefetch")?.addEventListener("click", () => {
  void prefetchCaptureWorklet().then(() => {
    (window as unknown as { __voicePrefetched: boolean }).__voicePrefetched = true;
  });
});
document.getElementById("record")?.addEventListener("click", () => recorder.press());
document.getElementById("stop")?.addEventListener("click", () => recorder.press());
document.getElementById("cancel")?.addEventListener("click", () => recorder.cancel());
document.getElementById("dispose")?.addEventListener("click", () => recorder.dispose());
