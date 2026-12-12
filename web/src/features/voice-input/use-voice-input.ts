/*
 * Voice input for one composer: the recorder, the device's transcription
 * route, and whether the button can record here at all. The recording goes
 * to `POST /api/voice/transcribe` through the view's device transport on the
 * `blob` stream class, as attachments do: the same way from the device's own
 * page and from a phone over the channel.
 */
import { useEffect, useRef, useState } from "react";
import { useVoiceProviders } from "@/features/settings/voice/use-voice-providers";
import { authHeader, noteUnauthorized } from "@/lib/auth";
import { useMachineRuntime } from "@/lib/machines/context";
import { voiceMicrophone } from "./microphone";
import { type Transcribe, type VoiceFailure, VoiceRecorder, VoiceRefusal, type VoiceState } from "./recorder";
import type { VoiceUnavailable } from "./voice-text";

const TRANSCRIBE = "/api/voice/transcribe";

/** A refusal's body as the device writes it: its code, sentence and the provider's words. */
function refusal(status: number, body: unknown): VoiceFailure {
  const record = body !== null && typeof body === "object" ? (body as Record<string, unknown>) : {};
  const code = typeof record.error === "string" ? record.error : status === 413 ? "too_long" : "unreachable";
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
  /** Why the button cannot record here; `null` when it can. */
  readonly unavailable: VoiceUnavailable | null;
  /** The reason has been asked for (the button pressed while it cannot record). */
  readonly explaining: boolean;
  /** The device's provider list has been read (or there is nothing to read): `unavailable` is settled. */
  readonly ready: boolean;
  press(): void;
  /** Esc or ×: the recording or transcription thrown away, a failure or a reason put away. */
  cancel(): void;
}

/** Voice input for a composer; `insert` puts the text where the cursor is. */
export function useVoiceInput(insert: (text: string) => void, enabled = true): VoiceInput {
  const runtime = useMachineRuntime();
  const providers = useVoiceProviders(enabled);
  const [state, setState] = useState<VoiceState>({ kind: "idle" });
  const [explaining, setExplaining] = useState(false);
  const insertRef = useRef(insert);
  insertRef.current = insert;
  const runtimeRef = useRef(runtime);
  runtimeRef.current = runtime;

  const recorderRef = useRef<VoiceRecorder | null>(null);
  if (!recorderRef.current) {
    const transcribe: Transcribe = async (wav, signal) => {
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
      const body: unknown = await res.json().catch(() => null);
      if (!res.ok) throw new VoiceRefusal(refusal(res.status, body));
      const text = body !== null && typeof body === "object" ? (body as { text?: unknown }).text : undefined;
      return typeof text === "string" ? text : "";
    };
    const recorder = new VoiceRecorder({
      open: (take, ended) => voiceMicrophone().open(take, ended),
      transcribe,
      insert: (text) => insertRef.current(text),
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
      live.delete(recorder);
      recorder.dispose();
    },
    [recorder],
  );

  // Esc throws away a recording or a transcription under way.
  const active = state.kind === "starting" || state.kind === "recording" || state.kind === "transcribing";
  useEffect(() => {
    if (!active) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || event.isComposing) return;
      event.preventDefault();
      recorder.cancel();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [active, recorder]);

  const support = voiceMicrophone().support();
  const list = providers.data;
  const unavailable: VoiceUnavailable | null =
    !enabled
      ? null
      : support !== "ok"
        ? support
        : list?.status === "unsupported"
          ? "old_device"
          : list?.status === "forbidden"
            ? "forbidden"
            : list?.status === "ok" && list.list.providers.length === 0
              ? "no_provider"
              : null;

  return {
    state,
    unavailable,
    explaining: explaining && unavailable !== null,
    ready: !enabled || support !== "ok" || !providers.isPending,
    press() {
      if (!enabled) return;
      if (unavailable) {
        setExplaining((was) => !was);
        return;
      }
      setExplaining(false);
      if (recorder.state.kind === "idle" || recorder.state.kind === "error" || recorder.state.kind === "denied") {
        for (const other of live) if (other !== recorder) other.cancel();
      }
      recorder.press();
    },
    cancel() {
      setExplaining(false);
      recorder.cancel();
    },
  };
}
