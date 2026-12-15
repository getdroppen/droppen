/*
 * One voice input at a time, from the button to the text: press to start
 * (the microphone is asked for), press again to stop, cancel to throw it
 * away. A recording stops by itself at 120 s and is transcribed; one under
 * half a second is refused here, with nothing sent. What the microphone
 * gives is brought to 16 kHz as it comes and kept as 16-bit samples; at the
 * stop it becomes one WAV file and goes to the device, and the text that
 * comes back is handed to `insert`. Nothing here touches the page: the
 * microphone, the upload, the clock and the insertion are the caller's.
 */
import { Resampler } from "./resample";
import { encodeWav, toPcm16, VOICE_SAMPLE_RATE } from "./wav";

/** The longest recording, as the server takes it: two minutes. */
export const MAX_RECORDING_MS = 120_000;
/** The shortest recording sent: anything shorter is refused here. */
export const MIN_RECORDING_MS = 500;
/** The samples a recording holds at most. */
export const MAX_RECORDING_SAMPLES = (MAX_RECORDING_MS / 1000) * VOICE_SAMPLE_RATE;

/**
 * Why a voice input failed: the transcription route's code (`invalid_key`,
 * `out_of_credit`, … `voice_no_provider`), or one of this side's —
 * `too_short`, `nothing_heard` (the provider heard no words),
 * `no_microphone`, `microphone_failed`, `unreachable` (the device did not
 * answer, or stopped answering mid-way), `bad_response` (its answer could not
 * be read) and `missing_key` (the device's 409 `invalid_key`: no key saved,
 * nothing sent). `detail` is the provider's own words, redacted by the device.
 */
export interface VoiceFailure {
  readonly code: string;
  readonly detail?: string;
  /** The device's sentence, for a code this page has no words for. */
  readonly hint?: string;
}

export type VoiceState =
  | { readonly kind: "idle" }
  /** The microphone is being asked for. */
  | { readonly kind: "starting" }
  /** Recording since `since` (the clock's time). */
  | { readonly kind: "recording"; readonly since: number }
  | { readonly kind: "transcribing" }
  | { readonly kind: "error"; readonly failure: VoiceFailure }
  /** The microphone was refused: by the reader, or by the browser's settings. */
  | { readonly kind: "denied" };

/** Where a live microphone hands what it hears. */
export interface MicrophoneSink {
  /** Samples (mono, at `rate`) as they come. */
  take(samples: Float32Array, rate: number): void;
  /** It stopped on its own (unplugged, or the system took it): what it gave is kept and sent. */
  ended(): void;
  /** It broke while recording (the audio thread failed): nothing it gave is kept. */
  failed(): void;
}

/** A live microphone. */
export interface Microphone {
  /**
   * Hand over what is still on its way (the audio thread's last, partial
   * piece), then resolve; bounded, so a thread that never answers does not
   * hold the stop. The tracks stay open until `stop`.
   */
  finish(): Promise<void>;
  /** Stop at once: every track released, nothing more handed over. */
  stop(): void;
}

/**
 * Open the microphone, handing what it hears to `sink`. Rejects with the
 * browser's `DOMException` when it cannot open. `signal` is the recording
 * thrown away while it opens: whatever was already taken (a granted stream,
 * the audio context) is released at once, and the promise rejects.
 */
export type OpenMicrophone = (sink: MicrophoneSink, signal: AbortSignal) => Promise<Microphone>;

/** Send a WAV file for transcription: the text, or a thrown `VoiceRefusal`. */
export type Transcribe = (wav: Uint8Array<ArrayBuffer>, signal: AbortSignal) => Promise<string>;

export interface VoiceClock {
  now(): number;
  setTimeout(run: () => void, ms: number): unknown;
  clearTimeout(handle: unknown): void;
}

const SYSTEM_CLOCK: VoiceClock = {
  now: () => Date.now(),
  setTimeout: (run, ms) => setTimeout(run, ms),
  clearTimeout: (handle) => clearTimeout(handle as ReturnType<typeof setTimeout>),
};

/**
 * What the microphone's refusal means: refused by the reader or the page's
 * settings, missing, or broken — or the recorder itself not loading
 * (`CaptureLoadError` in `microphone.ts`), which is no fault of the microphone.
 */
export function microphoneFailure(error: unknown): "denied" | VoiceFailure {
  const name = error !== null && typeof error === "object" && typeof (error as { name?: unknown }).name === "string" ? (error as { name: string }).name : "";
  if (name === "CaptureLoadError") return { code: "capture_load_failed" };
  if (name === "NotAllowedError" || name === "SecurityError" || name === "PermissionDeniedError") return "denied";
  if (name === "NotFoundError" || name === "OverconstrainedError" || name === "DevicesNotFoundError") return { code: "no_microphone" };
  return { code: "microphone_failed" };
}

/** A transcription the device refused, or could not be asked for: thrown by a `Transcribe`. */
export class VoiceRefusal extends Error {
  constructor(readonly failure: VoiceFailure) {
    super(failure.code);
    this.name = "VoiceRefusal";
  }
}

/** A transcription's failure: the refusal as the device said it; anything else, the device not answering. */
export function transcriptionFailure(error: unknown): VoiceFailure {
  return error instanceof VoiceRefusal ? error.failure : { code: "unreachable" };
}

export class VoiceRecorder {
  private current: VoiceState = { kind: "idle" };
  /** Bumped by every start, cancel and failure: work begun under an older one is dropped. */
  private generation = 0;
  /** The microphone being opened, to be thrown away by a cancel. */
  private opening: AbortController | null = null;
  private microphone: Microphone | null = null;
  private resampler: Resampler | null = null;
  private pieces: Int16Array[] = [];
  private samples = 0;
  /** Stopped, and waiting for the microphone's last piece. */
  private stopping = false;
  private timer: unknown = null;
  private abort: AbortController | null = null;
  private readonly clock: VoiceClock;

  constructor(
    private readonly deps: {
      open: OpenMicrophone;
      transcribe: Transcribe;
      /** The text a recording came back as, for the composer to put where the cursor is. */
      insert: (text: string) => void;
      onChange: (state: VoiceState) => void;
      clock?: VoiceClock;
    },
  ) {
    this.clock = deps.clock ?? SYSTEM_CLOCK;
  }

  get state(): VoiceState {
    return this.current;
  }

  /**
   * The audio held, counted from what is kept rather than the running count
   * (16 kHz samples, and input the resampler keeps): none once a recording is
   * sent, refused or thrown away.
   */
  get held(): number {
    return this.pieces.reduce((n, piece) => n + piece.length, 0) + (this.resampler?.buffered ?? 0);
  }

  /**
   * The button: from rest (or after a failure) start recording; while
   * recording stop and transcribe. Asking for the microphone and
   * transcribing are left to finish.
   */
  press(): void {
    const kind = this.current.kind;
    if (kind === "recording") this.finish();
    else if (kind === "idle" || kind === "error" || kind === "denied") this.start();
  }

  /** Esc or ×: throw the recording or the transcription away, or put a failure out of sight. */
  cancel(): void {
    if (this.current.kind === "idle") return;
    this.generation++;
    this.discard();
    this.set({ kind: "idle" });
  }

  /** The composer is going: nothing is kept, nothing more is reported. */
  dispose(): void {
    this.generation++;
    this.discard();
  }

  private set(state: VoiceState): void {
    this.current = state;
    this.deps.onChange(state);
  }

  /** Everything let go: the microphone (open or opening), the upload, and the audio. */
  private discard(): void {
    this.opening?.abort();
    this.opening = null;
    this.release();
    this.abort?.abort();
    this.abort = null;
    this.forget();
  }

  /** The audio dropped. */
  private forget(): void {
    this.pieces = [];
    this.samples = 0;
    this.resampler = null;
    this.stopping = false;
  }

  private start(): void {
    const generation = ++this.generation;
    this.forget();
    const opening = new AbortController();
    this.opening = opening;
    this.set({ kind: "starting" });
    const live = () => generation === this.generation;
    // Called at once, inside the press: a browser lets audio start only
    // from the reader's own gesture.
    let opened: Promise<Microphone>;
    try {
      opened = this.deps.open(
        {
          take: (samples, rate) => {
            if (live()) this.take(samples, rate);
          },
          ended: () => {
            if (live() && this.current.kind === "recording") this.finish();
          },
          failed: () => {
            if (live() && (this.current.kind === "recording" || this.current.kind === "starting")) this.fail({ code: "microphone_failed" });
          },
        },
        opening.signal,
      );
    } catch (error) {
      opened = Promise.reject(error);
    }
    opened.then(
      (microphone) => {
        if (!live()) {
          microphone.stop();
          return;
        }
        this.opening = null;
        this.microphone = microphone;
        this.timer = this.clock.setTimeout(() => {
          if (live() && this.current.kind === "recording") this.finish();
        }, MAX_RECORDING_MS);
        this.set({ kind: "recording", since: this.clock.now() });
      },
      (error: unknown) => {
        if (!live()) return;
        this.opening = null;
        const failure = microphoneFailure(error);
        this.set(failure === "denied" ? { kind: "denied" } : { kind: "error", failure });
      },
    );
  }

  private take(samples: Float32Array, rate: number): void {
    if (this.current.kind !== "recording" && this.current.kind !== "starting") return;
    if (!this.resampler || this.resampler.from !== rate) {
      if (this.resampler) this.keep(this.resampler.flush());
      this.resampler = new Resampler(rate);
    }
    this.keep(this.resampler.push(samples));
    if (this.samples >= MAX_RECORDING_SAMPLES && this.current.kind === "recording") this.finish();
  }

  /** Keep `samples` (16 kHz), as many as still fit under the longest recording. */
  private keep(samples: Float32Array): void {
    const room = MAX_RECORDING_SAMPLES - this.samples;
    if (room <= 0 || samples.length === 0) return;
    const kept = samples.length > room ? samples.subarray(0, room) : samples;
    this.pieces.push(toPcm16(kept));
    this.samples += kept.length;
  }

  /** Stop the microphone and its timer. */
  private release(): void {
    this.microphone?.stop();
    this.microphone = null;
    if (this.timer !== null) this.clock.clearTimeout(this.timer);
    this.timer = null;
  }

  /** The microphone broke: nothing it gave is kept or sent. */
  private fail(failure: VoiceFailure): void {
    this.generation++;
    this.discard();
    this.set({ kind: "error", failure });
  }

  /**
   * Stop recording: the microphone's last piece is waited for (briefly),
   * then too short a recording is refused and anything else transcribed.
   */
  private finish(): void {
    if (this.stopping) return;
    this.stopping = true;
    const generation = this.generation;
    if (this.timer !== null) this.clock.clearTimeout(this.timer);
    this.timer = null;
    const rest = this.microphone ? this.microphone.finish().catch(() => undefined) : Promise.resolve();
    void rest.then(() => {
      if (generation !== this.generation) return;
      this.release();
      this.send(generation);
    });
  }

  private send(generation: number): void {
    if (this.resampler) this.keep(this.resampler.flush());
    const long = (this.samples / VOICE_SAMPLE_RATE) * 1000 >= MIN_RECORDING_MS;
    const wav = long ? encodeWav(this.pieces) : null;
    this.forget();
    if (!wav) {
      this.set({ kind: "error", failure: { code: "too_short" } });
      return;
    }
    this.set({ kind: "transcribing" });
    const abort = new AbortController();
    this.abort = abort;
    this.deps.transcribe(wav, abort.signal).then(
      (text) => {
        if (generation !== this.generation) return;
        this.abort = null;
        const said = text.trim();
        if (!said) {
          this.set({ kind: "error", failure: { code: "nothing_heard" } });
          return;
        }
        this.deps.insert(said);
        this.set({ kind: "idle" });
      },
      (error: unknown) => {
        if (generation !== this.generation) return;
        this.abort = null;
        this.set({ kind: "error", failure: transcriptionFailure(error) });
      },
    );
  }
}
