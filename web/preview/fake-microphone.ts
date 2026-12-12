/**
 * The preview's microphone: synthetic, like everything else here. The page
 * has no real one to ask for (and a headless browser could not let audio
 * start without a gesture), so voice input's microphone is replaced
 * (`replaceVoiceMicrophone`) before the app mounts. What it "hears" is a
 * voice-like tone at 48 kHz, handed over in real time in the pieces the audio
 * worklet would: the composer resamples it, makes the WAV file and sends it to
 * the mock transcription route exactly as it would a recording.
 *
 * A scenario can have the browser refuse it (`denied`), have none at all
 * (`missing`), or be a page that cannot record (`insecure`, a plain http
 * address; `unsupported`, no microphone API).
 *
 * `<html data-preview-microphone="open|closed">` says whether it is live, so
 * a spec can see that a recording let it go.
 */
import { replaceVoiceMicrophone } from "@/features/voice-input/microphone";

export type PreviewMicrophone = "granted" | "denied" | "missing" | "insecure" | "unsupported";

const RATE = 48_000;
/** A piece every 50 ms, as a worklet's 2048-frame pieces come about every 43 ms. */
const PIECE_MS = 50;

export function installFakeMicrophone(mode: () => PreviewMicrophone): void {
  replaceVoiceMicrophone({
    support: () => {
      const now = mode();
      return now === "insecure" ? "insecure" : now === "unsupported" ? "unsupported" : "ok";
    },
    open: async (sink, signal) => {
      const now = mode();
      if (now === "denied") throw new DOMException("Permission denied", "NotAllowedError");
      if (now === "missing") throw new DOMException("Requested device not found", "NotFoundError");
      if (signal.aborted) throw new DOMException("The recording was cancelled", "AbortError");
      const root = document.documentElement;
      root.dataset.previewMicrophone = "open";
      let sample = 0;
      const timer = setInterval(() => {
        const piece = new Float32Array((RATE * PIECE_MS) / 1000);
        for (let i = 0; i < piece.length; i++, sample++) {
          const t = sample / RATE;
          // A pitch that wanders about 160 Hz, in syllables of about a fifth of a second.
          const pitch = 160 + 30 * Math.sin(2 * Math.PI * 1.3 * t);
          const syllable = 0.5 + 0.5 * Math.sin(2 * Math.PI * 4.5 * t);
          piece[i] = 0.25 * syllable * Math.sin(2 * Math.PI * pitch * t);
        }
        sink.take(piece, RATE);
      }, PIECE_MS);
      return {
        // Every piece is handed over as it is made: nothing is left to send.
        finish: async () => undefined,
        stop() {
          clearInterval(timer);
          root.dataset.previewMicrophone = "closed";
        },
      };
    },
  });
}
