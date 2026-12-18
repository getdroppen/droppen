/*
 * Voice input for one composer: the recorder, the device's transcription
 * route, whether the button can record here at all, and the levels the
 * recording modal's waveform draws (taken from what the microphone hands the
 * recorder, so neither capture nor encoding waits on them). The recording goes
 * to `POST /api/voice/transcribe` through the view's device transport on the
 * `blob` stream class, as attachments do: the same way from the device's own
 * page and from a phone over the channel.
 *
 * A recording belongs to the composer it was started in, while that one is
 * on screen: a composer hidden (a keep-alive screen switched away from) or
 * turned off lets its microphone go and throws the recording or the
 * transcription away, and so does the window crossing the phone breakpoint,
 * with a line that says so. Beside other panes, it records only while its pane is
 * the current one: the reader moving to another pane stops it as Esc does
 * (the sidebar and the world outside the page are no pane); a transcription
 * already on its way still comes back to its own composer. A transcript
 * that comes back while an input method is still composing waits for the
 * composition to end. The microphone button is rendered only when the device's
 * provider list has an available default provider (or while a recording or
 * transcription is already active); if the list is absent, unconfigured, or
 * has never been read successfully, the button is omitted. Once it is
 * rendered, the microphone gets ready (the browser's fetches its worklet), so
 * a press does not wait on the network for it. A recording or transcription
 * under way marks the tab, so that one lost with the page (a reload) is said
 * by the next page (`interrupted.ts`).
 */
import { useEffect, useId, useRef, useState } from "react";
import { isVoiceProviderAvailable, useVoiceProviders } from "@/features/settings/voice/use-voice-providers";
import { authHeader, noteUnauthorized } from "@/lib/auth";
import { isImeKeydown } from "@/lib/ime";
import { useMachineRuntime } from "@/lib/machines/context";
import { usePaneSeat } from "@/app/pane-seat";
import { usePaneTreeVisible } from "@/lib/pane-visibility";
import { registerUnsavedState, useUnsavedState } from "@/lib/unsaved-state";
import { dismissResizeCancel, noteResizeCancel } from "./cancel-notice";
import { holdVoiceUnderWay } from "./interrupted";
import { VoiceLevels } from "./levels";
import { voiceMicrophone } from "./microphone";
import { type Transcribe, type VoiceFailure, VoiceRecorder, VoiceRefusal, type VoiceState } from "./recorder";
import type { VoiceUnavailable } from "./voice-text";

const TRANSCRIBE = "/api/voice/transcribe";
/** The phone breakpoint, across which the app's layout is built anew. */
const WIDE = "(min-width: 768px)";

/** A refusal's body as the device writes it: its code, sentence and the provider's words. */
function refusal(status: number, body: unknown): VoiceFailure {
  const record = body !== null && typeof body === "object" ? (body as Record<string, unknown>) : {};
  let code = typeof record.error === "string" ? record.error : status === 413 ? "too_long" : "unreachable";
  // The device's own refusal, before anything is sent: no key is saved for
  // the provider. The provider refusing a key it was sent is a 502.
  if (status === 409 && code === "invalid_key") code = "missing_key";
  return {
    code,
    ...(typeof record.hint === "string" && record.hint ? { hint: record.hint } : {}),
    ...(typeof record.detail === "string" && record.detail ? { detail: record.detail } : {}),
  };
}

/** Recorders not at rest, so that starting one stops any other: one microphone at a time. */
const live = new Set<VoiceRecorder>();

export interface VoiceInput {
  readonly state: VoiceState;
  /** Whether an available default voice provider is configured and the button should render. */
  readonly visible: boolean;
  /** Why the button cannot record here; `null` when it can. */
  readonly unavailable: VoiceUnavailable | null;
  /** The reason has been asked for (the button pressed while it cannot record). */
  readonly explaining: boolean;
  /** The device's provider list has been read (or there is nothing to read): `unavailable` is settled. */
  readonly ready: boolean;
  /** How loud the recording is, bar by bar, for the waveform. */
  readonly levels: VoiceLevels;
  /** Its pane is the current one (or there are no panes): the field may take the focus back. */
  readonly here: boolean;
  /** The recording modal's id, for the button that opens it. */
  readonly dialogId: string;
  /** Start (once the provider list is in and the page can record), or stop: stopping always works. */
  press(): void;
  /** Esc or ×: the recording or transcription thrown away, a failure or a reason put away. */
  cancel(): void;
  /**
   * × pressed down: a transcript held back for the input method is thrown
   * away at once, before the press ends the composition (which would let it
   * in) and takes × away with it.
   */
  dropHeld(): void;
  /** The input method's composition ended: a transcript held back for it goes in now. */
  compositionEnded(): void;
}

export interface VoiceInputOptions {
  /** Off: no button, nothing asked of the device. */
  enabled?: boolean;
  /** Whether an input method is composing in the field: a transcript waits until it is not. */
  composing?: () => boolean;
}

/**
 * Voice input for a composer; `insert` puts the text where the cursor is.
 * `mayFocus` says the composer's pane is still the current one: from another
 * pane's, the text goes in without taking the focus (and with it the pane).
 */
export function useVoiceInput(
  insert: (text: string, mayFocus: boolean) => void,
  { enabled = true, composing }: VoiceInputOptions = {},
): VoiceInput {
  const runtime = useMachineRuntime();
  const providers = useVoiceProviders(enabled);
  const shown = usePaneTreeVisible();
  // Null outside any pane (a phone, a view not split): nothing else to move to.
  const current = usePaneSeat()?.attentive ?? true;
  const dialogId = useId();
  const [state, setState] = useState<VoiceState>({ kind: "idle" });
  const [explaining, setExplaining] = useState(false);
  const insertRef = useRef(insert);
  insertRef.current = insert;
  const currentRef = useRef(current);
  currentRef.current = current;
  const composingRef = useRef(composing);
  composingRef.current = composing;
  const runtimeRef = useRef(runtime);
  runtimeRef.current = runtime;
  /**
   * A transcript held back while an input method composes; dropped by a
   * cancel, a hide or the composer going. Meanwhile the button still shows
   * it transcribing, so Esc and × can throw it away.
   */
  const pendingRef = useRef<string | null>(null);
  const [held, setHeld] = useState(false);
  /** Bumped whenever a held-back transcript is dropped, so one already on its way in is dropped too. */
  const dropped = useRef(0);
  const drop = () => {
    pendingRef.current = null;
    dropped.current++;
    setHeld(false);
  };

  const levelsRef = useRef<VoiceLevels | null>(null);
  levelsRef.current ??= new VoiceLevels();
  const levels = levelsRef.current;

  const recorderRef = useRef<VoiceRecorder | null>(null);
  if (!recorderRef.current) {
    const transcribe: Transcribe = async (wav, signal) => {
      const release = registerUnsavedState("voice-transcribing");
      try {
        const form = new FormData();
        form.append("audio", new Blob([wav], { type: "audio/wav" }), "recording.wav");
        let res: Response;
        try {
          // Multipart: outside the typed client, so the bearer token and the
          // 401 handling are repeated by hand, as for uploads.
          res = await runtimeRef.current.transport.fetch(
            new Request(TRANSCRIBE, { method: "POST", headers: authHeader(), body: form, signal }),
            { class: "blob" },
          );
        } catch (error) {
          if (signal.aborted) throw error;
          throw new VoiceRefusal({ code: "unreachable" });
        }
        if (res.status === 401) noteUnauthorized(TRANSCRIBE);
        // The body read to the end: a channel that drops after the headers is
        // the device not answering, not a recording with no words in it.
        let raw: string;
        try {
          raw = await res.text();
        } catch (error) {
          if (signal.aborted) throw error;
          throw new VoiceRefusal({ code: "unreachable" });
        }
        let body: unknown = null;
        try {
          body = raw ? JSON.parse(raw) : null;
        } catch {
          body = null;
        }
        if (!res.ok) throw new VoiceRefusal(refusal(res.status, body));
        // Only a well-formed answer's empty text means nothing was heard.
        const text = body !== null && typeof body === "object" ? (body as { text?: unknown }).text : undefined;
        if (typeof text !== "string") throw new VoiceRefusal({ code: "bad_response" });
        return text;
      } finally {
        release();
      }
    };
    const recorder = new VoiceRecorder({
      // What the microphone hears goes to the waveform too, as it is handed over.
      open: (sink, signal) => {
        levels.reset();
        return voiceMicrophone().open(
          {
            ...sink,
            take: (samples, rate) => {
              levels.push(samples, rate);
              sink.take(samples, rate);
            },
          },
          signal,
        );
      },
      transcribe,
      insert: (text) => {
        if (composingRef.current?.()) {
          pendingRef.current = text;
          setHeld(true);
        } else insertRef.current(text, currentRef.current);
      },
      onChange: (next) => {
        if (next.kind === "idle" || next.kind === "error" || next.kind === "denied") live.delete(recorder);
        else live.add(recorder);
        setState(next);
      },
    });
    recorderRef.current = recorder;
  }
  const recorder = recorderRef.current;

  useEffect(
    () => () => {
      pendingRef.current = null;
      dropped.current++;
      live.delete(recorder);
      recorder.dispose();
    },
    [recorder],
  );

  // Off screen (a keep-alive screen switched away from) or turned off: the
  // microphone is let go and the recording or transcription thrown away.
  // Provider availability changes do not cancel an active recording or
  // transcription; if the provider was removed, transcription answers 409 and
  // the modal shows its failure view.
  useEffect(() => {
    if (shown && enabled) return;
    pendingRef.current = null;
    dropped.current++;
    setHeld(false);
    setExplaining(false);
    recorder.cancel();
  }, [shown, enabled, recorder]);

  // Another pane taken up (the focus moved into it): a recording here is
  // thrown away, the microphone let go and nothing sent. A transcription
  // already on its way comes back here, without taking the focus.
  const recording = state.kind === "starting" || state.kind === "recording";
  useEffect(() => {
    if (!current && recording) recorder.cancel();
  }, [current, recording, recorder]);

  // What the button shows: a transcript held for the input method is still on its way.
  const shownState: VoiceState = held ? { kind: "transcribing" } : state;
  useUnsavedState("voice-recording", shownState.kind === "starting" || shownState.kind === "recording");
  useUnsavedState("voice-transcribing", shownState.kind === "transcribing");
  // Esc throws away a recording or a transcription under way.
  const active = shownState.kind === "starting" || shownState.kind === "recording" || shownState.kind === "transcribing";
  const support = voiceMicrophone().support();
  const providerAvailable = isVoiceProviderAvailable(providers.data, providers.isLoadingError);
  const visible = enabled && (providerAvailable || active);
  const unavailable: VoiceUnavailable | null = !visible ? null : support !== "ok" ? support : null;
  // Offered here: ready the microphone ahead of a press.
  useEffect(() => {
    if (visible && support === "ok") voiceMicrophone().prepare?.();
  }, [visible, support]);
  // Under way: a page that goes now loses it, and the next one says so.
  const underWay = shownState.kind === "recording" || shownState.kind === "transcribing";
  useEffect(() => (underWay ? holdVoiceUnderWay() : undefined), [underWay]);
  useEffect(() => {
    if (!active) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || isImeKeydown(event)) return;
      event.preventDefault();
      pendingRef.current = null;
      dropped.current++;
      setHeld(false);
      recorder.cancel();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [active, recorder]);

  // The window crossing the phone breakpoint builds the layout anew (the
  // panes beside the routed view go, the routed view's composer is another
  // one): a recording or transcription under way is thrown away as by Esc,
  // the draft left as it was, and a line says why (`cancel-notice.tsx`): kept
  // outside the composer, which may be going, and shown by one on screen.
  // When this one goes with the layout, its going says it.
  useEffect(() => {
    if (!active) return;
    const query = window.matchMedia(WIDE);
    const side = query.matches;
    let done = false;
    const crossed = () => {
      if (done || query.matches === side) return;
      done = true;
      pendingRef.current = null;
      dropped.current++;
      setHeld(false);
      recorder.cancel();
      noteResizeCancel();
    };
    query.addEventListener("change", crossed);
    return () => {
      query.removeEventListener("change", crossed);
      crossed();
    };
  }, [active, recorder]);

  const ready = !enabled || visible;
  return {
    state: shownState,
    visible,
    unavailable,
    explaining: visible && explaining && unavailable !== null,
    ready,
    levels,
    here: current,
    dialogId,
    press() {
      if (!enabled) return;
      const kind = recorder.state.kind;
      // Stopping never depends on what the device's list says.
      if (kind === "recording") {
        recorder.press();
        return;
      }
      if (!visible) return;
      if (kind !== "idle" && kind !== "error" && kind !== "denied") return;
      if (unavailable) {
        setExplaining((was) => !was);
        return;
      }
      setExplaining(false);
      for (const other of live) if (other !== recorder) other.cancel();
      // A line about a recording before this one is not this one's.
      dismissResizeCancel();
      recorder.press();
    },
    cancel() {
      drop();
      setExplaining(false);
      recorder.cancel();
    },
    dropHeld() {
      if (pendingRef.current !== null) drop();
    },
    compositionEnded() {
      const said = pendingRef.current;
      if (said === null) return;
      pendingRef.current = null;
      setHeld(false);
      const token = dropped.current;
      // After the composition's own commit has reached the field and the draft.
      setTimeout(() => {
        if (dropped.current === token) insertRef.current(said, currentRef.current);
      }, 0);
    },
  };
}
