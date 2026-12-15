/**
 * The preview's microphone: synthetic, like everything else here. The page
 * has no real one to ask for (and a headless browser could not let audio
 * start without a gesture), so voice input's microphone is replaced
 * (`replaceVoiceMicrophone`) before the app mounts. What it "hears" is a
 * voice-like tone at 48 kHz (phrases with breaths between them, syllables
 * from a murmur to a stressed word), handed over in real time in the pieces
 * the audio worklet would: the composer resamples it, makes the WAV file and
 * sends it to the mock transcription route exactly as it would a recording.
 *
 * A scenario can have the browser refuse it (`denied`), have none at all
 * (`missing`), have the recorder's own file not load (`unloaded`, as the
 * browser's microphone fails when its capture worklet cannot be fetched), or
 * be a page that cannot record (`insecure`, a plain http address;
 * `unsupported`, no microphone API).
 *
 * `<html data-preview-microphone="open|closed">` says whether it is live, so
 * a spec can see that a recording let it go.
 */
import { CaptureLoadError, replaceVoiceMicrophone } from "@/features/voice-input/microphone";

export type PreviewMicrophone = "granted" | "denied" | "missing" | "unloaded" | "insecure" | "unsupported";

const RATE = 48_000;
/** A piece every 50 ms, as a worklet's 2048-frame pieces come about every 43 ms. */
const PIECE_MS = 50;
/** Syllables a second. */
const SYLLABLES = 4.2;
/** Phrases and the breaths after them, in seconds: said over and over, about nine seconds a round. */
const PHRASES = [
  { says: 1.9, rests: 0.6 },
  { says: 1.0, rests: 0.45 },
  { says: 2.5, rests: 0.85 },
  { says: 1.4, rests: 0.5 },
];
const ROUND = PHRASES.reduce((sum, phrase) => sum + phrase.says + phrase.rests, 0);

/** A steady number in [0, 1) for each whole `n`: how loud a syllable happens to be. */
const chance = (n: number) => {
  const x = Math.sin(n * 12.9898 + 78.233) * 43758.5453;
  return x - Math.floor(x);
};

/**
 * How loud the voice is at `t` s, from 0 (a breath) to 1: syllables of their
 * own loudness, from a murmur to a stressed word, within phrases that swell
 * and fall away.
 */
function voiceAt(t: number): number {
  let at = t % ROUND;
  for (const phrase of PHRASES) {
    if (at < phrase.says) {
      const swell = Math.sin((Math.PI * at) / phrase.says) ** 0.6;
      const syllable = Math.abs(Math.sin(Math.PI * SYLLABLES * t)) ** 1.5;
      const stress = 0.06 + 0.94 * chance(Math.floor(t * SYLLABLES)) ** 1.8;
      return swell * syllable * stress;
    }
    at -= phrase.says;
    if (at < phrase.rests) return 0;
    at -= phrase.rests;
  }
  return 0;
}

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
      if (now === "unloaded") throw new CaptureLoadError(new TypeError("Load failed"));
      if (signal.aborted) throw new DOMException("The recording was cancelled", "AbortError");
      const root = document.documentElement;
      root.dataset.previewMicrophone = "open";
      let sample = 0;
      const timer = setInterval(() => {
        const piece = new Float32Array((RATE * PIECE_MS) / 1000);
        for (let i = 0; i < piece.length; i++, sample++) {
          const t = sample / RATE;
          // A pitch that wanders about 160 Hz, as loud as the voice is just
          // then, over a quiet room's hum: the waveform moves as it would for
          // speech, with its pauses, its murmurs and its stressed words.
          const pitch = 160 + 30 * Math.sin(2 * Math.PI * 1.3 * t);
          piece[i] = 0.4 * voiceAt(t) * Math.sin(2 * Math.PI * pitch * t) + 0.0015 * Math.sin(2 * Math.PI * 50 * t);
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
