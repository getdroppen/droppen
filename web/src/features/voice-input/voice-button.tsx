/*
 * Voice input in the composer: the microphone button beside send, and the
 * line above the toolbar that says why the button cannot record here.
 * Pressing it opens the recording modal (`voice-modal.tsx`), where the
 * recording, the transcription and a failure are shown. Where the page cannot
 * record at all — not a secure page, no microphone API, no provider yet, a
 * provider list that could not be read — it stays, greyed, opens nothing,
 * and pressing it says why.
 */
import { MicrophoneIcon, MicrophoneSlashIcon, WarningCircleIcon, XIcon } from "@phosphor-icons/react";
import { useTranslation } from "react-i18next";
import { useMachineNavigate } from "@/app/machine-route";
import { cn } from "@/lib/cn";
import type { VoiceInput } from "./use-voice-input";
import { voiceUnavailableText } from "./voice-text";

const GHOST =
  "flex size-6 shrink-0 items-center justify-center text-muted hover:bg-hover hover:text-fg disabled:pointer-events-none disabled:opacity-40";

/** The button. Its state (`data-voice-state`) is the modal's while that is open. */
export function VoiceControls({ voice, disabled = false }: { voice: VoiceInput; disabled?: boolean }) {
  const { t } = useTranslation();
  const { state } = voice;
  const unavailable = voice.unavailable !== null;
  const label = unavailable && voice.unavailable !== "no_provider" ? t("voice input unavailable") : t("voice input");
  return (
    <span
      data-voice-state={unavailable && state.kind === "idle" ? `unavailable-${voice.unavailable}` : state.kind}
      data-voice-ready={voice.ready ? "" : undefined}
      className="flex shrink-0 items-center"
    >
      <button
        type="button"
        data-voice-button=""
        disabled={disabled}
        // Until the device's list is in, pressing does nothing: it is not yet known whether it can transcribe.
        aria-disabled={unavailable || !voice.ready || undefined}
        // It says it opens the recording modal only where pressing does.
        aria-haspopup={unavailable || !voice.ready ? undefined : "dialog"}
        aria-controls={state.kind === "idle" ? undefined : voice.dialogId}
        title={label}
        aria-label={label}
        onClick={() => voice.press()}
        className={cn(GHOST, unavailable && voice.unavailable !== "no_provider" && "opacity-40")}
      >
        {state.kind === "denied" ? <MicrophoneSlashIcon className="size-3.5" /> : <MicrophoneIcon className="size-3.5" />}
      </button>
    </span>
  );
}

/** The line above the toolbar: why the button cannot record here, once it is pressed. */
export function VoiceNotice({ voice }: { voice: VoiceInput }) {
  const { t } = useTranslation();
  const navigate = useMachineNavigate();
  const reason = voice.explaining ? voice.unavailable : null;
  if (!reason) return null;
  const toSettings = reason === "no_provider";
  // A list that could not be read is a connection problem, not a step still to take.
  const problem = reason === "unreachable";
  return (
    <div
      role={problem ? "alert" : "status"}
      data-voice-notice={reason}
      data-signal={problem ? "failed" : undefined}
      className="flex items-start gap-1.5 px-2.5 pb-1 text-2xs leading-4"
    >
      {problem && <WarningCircleIcon className="mt-px size-3 shrink-0 text-danger" />}
      <span className={cn("min-w-0 flex-1", problem ? "text-danger" : "text-muted")}>
        {voiceUnavailableText(reason, t)}
        {toSettings && (
          <button
            type="button"
            onClick={() => void navigate({ to: "/settings", search: { section: "voice" } })}
            className="ml-1.5 font-mono text-muted underline underline-offset-2 hover:text-fg"
          >
            {t("Settings")} › {t("voice input")}
          </button>
        )}
        {problem && (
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
