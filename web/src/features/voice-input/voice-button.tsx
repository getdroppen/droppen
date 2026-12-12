/*
 * Voice input in the composer: the microphone button beside send, and the one
 * line above the toolbar that says why a recording failed or why the button
 * cannot record here. The button's states: at rest (the microphone), asking
 * for the microphone, recording (a live dot, the time, × and stop),
 * transcribing (× to throw it away), failed, and refused by the browser (the
 * microphone struck through). Where the page cannot record at all — not a
 * secure page, no microphone API, no provider yet — it stays, greyed, and
 * pressing it says why.
 */
import { CircleNotchIcon, MicrophoneIcon, MicrophoneSlashIcon, StopIcon, WarningCircleIcon, XIcon } from "@phosphor-icons/react";
import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { useMachineNavigate } from "@/app/machine-route";
import { LiveDot } from "@/components/live-dot";
import { cn } from "@/lib/cn";
import type { VoiceInput } from "./use-voice-input";
import { recordingClock, SETTINGS_CODES, voiceDeniedText, voiceFailureText, voiceUnavailableText } from "./voice-text";

const GHOST =
  "flex size-6 shrink-0 items-center justify-center text-muted hover:bg-hover hover:text-fg disabled:pointer-events-none disabled:opacity-40";

/** The time since `since`, ticking while it shows. */
function RecordingTime({ since }: { since: number }) {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), 500);
    return () => clearInterval(timer);
  }, []);
  return <span className="font-mono text-2xs text-fg tabular-nums">{recordingClock(now - since)}</span>;
}

function CancelButton({ voice, label }: { voice: VoiceInput; label: string }) {
  return (
    <button
      type="button"
      data-voice-cancel=""
      title={label}
      aria-label={label}
      // Mid-composition the press itself ends the composition, which lets a
      // held transcript in and takes × away before its click: drop it first.
      // The main button only: a right press opens the menu and cancels nothing.
      onPointerDown={(e) => {
        if (e.button === 0) voice.dropHeld();
      }}
      onClick={() => voice.cancel()}
      className={GHOST}
    >
      <XIcon className="size-3.5" />
    </button>
  );
}

/** The button and, while it works, what it is doing. */
export function VoiceControls({ voice, disabled = false }: { voice: VoiceInput; disabled?: boolean }) {
  const { t } = useTranslation();
  const { state } = voice;
  if (state.kind === "recording") {
    const stop = t("stop and transcribe");
    return (
      <span data-voice-state="recording" className="flex shrink-0 items-center gap-0.5">
        <span className="flex h-6 items-center gap-1.5 px-1" title={t("recording")}>
          <LiveDot className="bg-ok" />
          <RecordingTime since={state.since} />
        </span>
        <CancelButton voice={voice} label={t("cancel recording (Esc)")} />
        <button
          type="button"
          data-voice-button=""
          aria-pressed="true"
          title={stop}
          aria-label={stop}
          onClick={() => voice.press()}
          className="flex size-6 shrink-0 items-center justify-center border border-border-strong text-fg hover:bg-hover"
        >
          <StopIcon className="size-3.5" />
        </button>
      </span>
    );
  }
  if (state.kind === "transcribing" || state.kind === "starting") {
    const transcribing = state.kind === "transcribing";
    return (
      <span data-voice-state={state.kind} className="flex shrink-0 items-center gap-0.5">
        {transcribing && <span className="px-1 font-mono text-2xs text-muted">{t("transcribing…")}</span>}
        <CancelButton voice={voice} label={transcribing ? t("cancel transcription (Esc)") : t("cancel recording (Esc)")} />
        <span data-voice-button="" aria-busy="true" className="flex size-6 shrink-0 items-center justify-center text-muted">
          <CircleNotchIcon className="size-3.5 animate-spin" />
        </span>
      </span>
    );
  }
  const denied = state.kind === "denied";
  const unavailable = voice.unavailable !== null;
  const label = unavailable && voice.unavailable !== "no_provider" ? t("voice input unavailable") : t("voice input");
  return (
    <span
      data-voice-state={unavailable ? `unavailable-${voice.unavailable}` : state.kind}
      data-voice-ready={voice.ready ? "" : undefined}
      className="flex shrink-0 items-center"
    >
      <button
        type="button"
        data-voice-button=""
        disabled={disabled}
        // Until the device's list is in, pressing does nothing: it is not yet known whether it can transcribe.
        aria-disabled={unavailable || !voice.ready || undefined}
        title={label}
        aria-label={label}
        onClick={() => voice.press()}
        className={cn(GHOST, unavailable && voice.unavailable !== "no_provider" && "opacity-40")}
      >
        {denied ? <MicrophoneSlashIcon className="size-3.5" /> : <MicrophoneIcon className="size-3.5" />}
      </button>
    </span>
  );
}

/** The line above the toolbar: why a recording failed, or why the button cannot record here. */
export function VoiceNotice({ voice }: { voice: VoiceInput }) {
  const { t } = useTranslation();
  const navigate = useMachineNavigate();
  const { state } = voice;
  const failure = state.kind === "error" ? state.failure : null;
  const reason = voice.explaining ? voice.unavailable : null;
  let text: string;
  if (failure) text = voiceFailureText(failure, t);
  else if (state.kind === "denied") text = voiceDeniedText(t);
  else if (reason) text = voiceUnavailableText(reason, t);
  else return null;
  const toSettings = (failure && SETTINGS_CODES.has(failure.code)) || reason === "no_provider";
  // A list that could not be read is a connection problem, not a step still to take.
  const problem = !!failure || state.kind === "denied" || reason === "unreachable";
  return (
    <div
      role={problem ? "alert" : "status"}
      data-voice-notice={failure ? failure.code : state.kind === "denied" ? "denied" : reason}
      data-signal={problem ? "failed" : undefined}
      className="flex items-start gap-1.5 px-2.5 pb-1 text-2xs leading-4"
    >
      {problem && <WarningCircleIcon className="mt-px size-3 shrink-0 text-danger" />}
      <span className={cn("min-w-0 flex-1", problem ? "text-danger" : "text-muted")}>
        {text}
        {failure?.detail && <span className="ml-1 font-mono break-words text-faint">{failure.detail}</span>}
        {toSettings && (
          <button
            type="button"
            onClick={() => void navigate({ to: "/settings", search: { section: "voice" } })}
            className="ml-1.5 font-mono text-muted underline underline-offset-2 hover:text-fg"
          >
            {t("Settings")} › {t("voice input")}
          </button>
        )}
        {reason === "unreachable" && (
          <button type="button" onClick={() => voice.retry()} className="ml-1.5 font-mono text-muted underline underline-offset-2 hover:text-fg">
            {t("retry")}
          </button>
        )}
      </span>
      <button type="button" title={t("dismiss")} aria-label={t("dismiss")} onClick={() => voice.cancel()} className="flex size-4 shrink-0 items-center justify-center text-faint hover:text-fg">
        <XIcon className="size-3" />
      </button>
    </div>
  );
}
