/*
 * Voice input in the composer: the microphone button beside send, and the
 * line above the toolbar that says why the browser cannot record here.
 * Pressing it opens the recording modal (`voice-modal.tsx`), where the
 * recording, the transcription and a failure are shown. When no voice provider
 * is available, the button is not rendered. When a provider is available but
 * the page or browser cannot record (insecure origin or missing capture API),
 * the button stays greyed, opens nothing, and pressing it says why.
 */
import { MicrophoneIcon, MicrophoneSlashIcon, XIcon } from "@phosphor-icons/react";
import { useTranslation } from "react-i18next";
import { cn } from "@/lib/cn";
import type { VoiceInput } from "./use-voice-input";
import { voiceUnavailableText } from "./voice-text";

const GHOST =
  "flex size-7.5 shrink-0 cursor-pointer items-center justify-center rounded-sm text-muted transition-colors hover:bg-hover hover:text-fg disabled:pointer-events-none disabled:opacity-40";

/** The button. Its state (`data-voice-state`) is the modal's while that is open. */
export function VoiceControls({ voice, disabled = false }: { voice: VoiceInput; disabled?: boolean }) {
  const { t } = useTranslation();
  if (!voice.visible) return null;
  const { state } = voice;
  const unavailable = voice.unavailable !== null;
  const label = unavailable ? t("voice input unavailable") : t("voice input");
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
        aria-disabled={unavailable || !voice.ready || undefined}
        // It says it opens the recording modal only where pressing does.
        aria-haspopup={unavailable || !voice.ready ? undefined : "dialog"}
        aria-controls={state.kind === "idle" ? undefined : voice.dialogId}
        title={label}
        aria-label={label}
        onClick={() => voice.press()}
        className={cn(GHOST, unavailable && "opacity-40")}
      >
        {state.kind === "denied" ? <MicrophoneSlashIcon className="size-4.5" /> : <MicrophoneIcon className="size-4.5" />}
      </button>
    </span>
  );
}

/** The line above the toolbar: why the browser cannot record here, once pressed. */
export function VoiceNotice({ voice }: { voice: VoiceInput }) {
  const { t } = useTranslation();
  const reason = voice.visible && voice.explaining ? voice.unavailable : null;
  if (!reason) return null;
  return (
    <div
      role="status"
      data-voice-notice={reason}
      className="flex items-start gap-1.5 px-2.5 pb-1 text-2xs leading-4"
    >
      <span className="min-w-0 flex-1 text-muted">{voiceUnavailableText(reason, t)}</span>
      <button type="button" title={t("dismiss")} aria-label={t("dismiss")} onClick={() => voice.cancel()} className="flex size-4 shrink-0 items-center justify-center text-faint hover:text-fg">
        <XIcon className="size-3" />
      </button>
    </div>
  );
}
