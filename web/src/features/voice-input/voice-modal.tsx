/*
 * The recording modal. Pressing the microphone opens it and starts
 * recording: a centred dialog on a desktop, a sheet from the bottom edge on
 * a phone (< 768px), with the app's dialog surface (`bg`, a 1px
 * `border-strong` line, square corners, no shadow). It shows the live
 * waveform and the time (two minutes at most), and one large button, 44px
 * high, to stop and transcribe; the focus starts on it, so Enter or Space
 * stops. Esc or × throws the recording away, as before. A press outside does
 * not close it: a stray tap must not lose a recording.
 *
 * Asking for the microphone, transcribing and a failure stay in it. A
 * failure says why, with "record again" and "close"; the message in the
 * composer is never touched. Once the text is in, it closes, and the focus
 * goes back to the field, after what went in (the composer's `finalFocus`).
 */
import { Dialog as BaseDialog } from "@base-ui/react/dialog";
import { CircleNotchIcon, MicrophoneSlashIcon, StopIcon, WarningCircleIcon, XIcon } from "@phosphor-icons/react";
import { useEffect, useRef, useState, useSyncExternalStore } from "react";
import { useTranslation } from "react-i18next";
import { useMediaQuery } from "usehooks-ts";
import { useMachineNavigate } from "@/app/machine-route";
import { LiveDot } from "@/components/live-dot";
import { buttonVariants } from "@/components/ui/button";
import { cn } from "@/lib/cn";
import { usePrefersReducedMotion } from "@/lib/reduced-motion";
import { LEVEL_BARS, type VoiceLevels } from "./levels";
import { MAX_RECORDING_MS, type VoiceState } from "./recorder";
import type { VoiceInput } from "./use-voice-input";
import { recordingClock, SETTINGS_CODES, voiceDeniedText, voiceFailureText } from "./voice-text";

/** The shared dialog's place and surface (`components/ui/dialog.tsx`). */
const CENTRED =
  "fixed top-[calc(50%+env(safe-area-inset-top,0px)/2)] left-1/2 z-50 max-h-[calc(100dvh-2rem-env(safe-area-inset-top,0px))] w-[min(26rem,calc(100vw-2rem))] -translate-x-1/2 -translate-y-1/2 overflow-y-auto border border-border-strong bg-bg outline-none";
/** The phone's bottom sheet (`components/ui/bottom-sheet.tsx`). */
const SHEET =
  "popup-motion fixed inset-x-0 bottom-0 z-50 flex max-h-[70dvh] flex-col overflow-y-auto border-t border-border-strong bg-bg pb-safe px-safe outline-none";

/** The last part of a recording that says how long is left. */
const LAST_MS = 15_000;

/** The modal's buttons: 44px high, for a finger as much as a pointer. */
const PRIMARY = cn(buttonVariants({ variant: "primary", size: "lg" }), "h-11 min-w-0 flex-1 aria-disabled:cursor-default aria-disabled:opacity-60");
const SECONDARY = cn(buttonVariants({ variant: "secondary", size: "lg" }), "h-11");

/** The time since `since`, ticking while it shows. */
function useElapsed(since: number | null): number {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    if (since === null) return;
    setNow(Date.now());
    const timer = setInterval(() => setNow(Date.now()), 500);
    return () => clearInterval(timer);
  }, [since]);
  return since === null ? 0 : Math.max(0, now - since);
}

/**
 * The waveform: a bar per 50 ms of what the microphone hears, the newest at
 * the right, the oldest leaving at the left; places not yet heard are a 2px
 * line. With less motion asked for, one level bar that fills and empties in
 * place instead.
 */
export function VoiceWaveform({ levels, live }: { levels: VoiceLevels; live: boolean }) {
  const { t } = useTranslation();
  const bars = useSyncExternalStore(levels.subscribe, levels.current, levels.current);
  const still = usePrefersReducedMotion();
  if (still) {
    const level = Math.round((bars.at(-1) ?? 0) * 100);
    return (
      <div className="flex h-16 items-center">
        <div
          data-voice-meter=""
          role="meter"
          aria-label={t("input level")}
          aria-valuemin={0}
          aria-valuemax={100}
          aria-valuenow={level}
          className="h-2 w-full border border-border-strong"
        >
          <div className={cn("h-full", live ? "bg-fg" : "bg-faint")} style={{ width: `${level}%` }} />
        </div>
      </div>
    );
  }
  const empty = LEVEL_BARS - bars.length;
  return (
    <div data-voice-waveform="" data-bars={bars.length} aria-hidden="true" className="flex h-16 items-center gap-0.5">
      {Array.from({ length: LEVEL_BARS }, (_, i) => {
        const level = i < empty ? null : bars[i - empty]!;
        return (
          <span
            key={i}
            className={cn("min-w-0 flex-1", level === null ? "bg-border" : live ? "bg-fg" : "bg-faint")}
            style={{ height: level === null ? 2 : `max(2px, ${Math.round(level * 100)}%)` }}
          />
        );
      })}
    </div>
  );
}

/** What the modal says on its first line: the state, and the time while recording. */
function StatusLine({ state }: { state: VoiceState }) {
  const { t } = useTranslation();
  const elapsed = useElapsed(state.kind === "recording" ? state.since : null);
  if (state.kind === "recording") {
    return (
      <div className="flex items-center gap-2">
        <LiveDot className="bg-ok" />
        <span className="text-xs text-fg">{t("recording")}</span>
        <span data-voice-clock="" className="ml-auto font-mono text-sm text-fg tabular-nums">
          {recordingClock(elapsed)}
          <span className="text-faint"> / {recordingClock(MAX_RECORDING_MS)}</span>
        </span>
      </div>
    );
  }
  const text = state.kind === "starting" ? t("waiting for the microphone…") : t("transcribing…");
  return (
    <div className="flex items-center gap-2">
      <CircleNotchIcon className="size-3.5 animate-spin text-muted" />
      <span className="text-xs text-muted">{text}</span>
    </div>
  );
}

/** The line under the waveform: what happens next. */
function Hint({ state }: { state: VoiceState }) {
  const { t } = useTranslation();
  const elapsed = useElapsed(state.kind === "recording" ? state.since : null);
  if (state.kind === "starting") return <p className="text-xs text-muted">{t("Allow the microphone if the browser asks.")}</p>;
  if (state.kind === "transcribing") return <p className="text-xs text-muted">{t("The text goes in where the cursor was. Nothing is sent.")}</p>;
  const left = MAX_RECORDING_MS - elapsed;
  if (left <= LAST_MS) {
    return (
      <p data-voice-ending="" className="text-xs text-warn-fg">
        {t("{{left}} left: the recording stops at {{max}} and is transcribed.", { left: recordingClock(left + 999), max: recordingClock(MAX_RECORDING_MS) })}
      </p>
    );
  }
  return <p className="text-xs text-muted">{t("Up to {{max}}: the recording stops by itself and is transcribed.", { max: recordingClock(MAX_RECORDING_MS) })}</p>;
}

/** A failure, or the microphone refused: why, and the way to Settings where that is where it is fixed. */
function Failure({ state, voice }: { state: VoiceState & { kind: "error" | "denied" }; voice: VoiceInput }) {
  const { t } = useTranslation();
  const navigate = useMachineNavigate();
  const failure = state.kind === "error" ? state.failure : null;
  const toSettings = failure !== null && SETTINGS_CODES.has(failure.code);
  return (
    <div role="alert" data-voice-notice={failure ? failure.code : "denied"} data-signal="failed" className="flex items-start gap-2 py-1">
      {failure ? (
        <WarningCircleIcon className="mt-0.5 size-4 shrink-0 text-danger" />
      ) : (
        <MicrophoneSlashIcon className="mt-0.5 size-4 shrink-0 text-danger" />
      )}
      <p className="min-w-0 flex-1 text-sm break-words text-danger">
        {failure ? voiceFailureText(failure, t) : voiceDeniedText(t)}
        {failure?.detail && <span className="ml-1 font-mono text-xs break-words text-faint">{failure.detail}</span>}
        {toSettings && (
          <button
            type="button"
            onClick={() => {
              voice.cancel();
              void navigate({ to: "/settings", search: { section: "voice" } });
            }}
            className="ml-1.5 font-mono text-xs text-muted underline underline-offset-2 hover:text-fg"
          >
            {t("Settings")} › {t("voice input")}
          </button>
        )}
      </p>
    </div>
  );
}

export function VoiceModal({
  voice,
  finalFocus,
  popupRef,
}: {
  voice: VoiceInput;
  /** Where the focus goes once it closes: the composer's field, or nowhere. */
  finalFocus: () => HTMLElement | false;
  /** The modal's box: its controls count as the composer's own. */
  popupRef?: React.Ref<HTMLDivElement>;
}) {
  const { t } = useTranslation();
  const desktop = useMediaQuery("(min-width: 768px)");
  const primary = useRef<HTMLButtonElement>(null);
  const { state } = voice;
  const open = state.kind !== "idle";
  // While it closes, it goes on showing what it showed.
  const lastRef = useRef<Exclude<VoiceState, { kind: "idle" }>>({ kind: "starting" });
  if (state.kind !== "idle") lastRef.current = state;
  const shown = lastRef.current;
  const failed = shown.kind === "error" || shown.kind === "denied";
  const busy = shown.kind === "starting" || shown.kind === "transcribing";
  const cancelLabel = shown.kind === "transcribing" ? t("cancel transcription (Esc)") : failed ? t("close") : t("cancel recording (Esc)");
  return (
    <BaseDialog.Root
      open={open}
      // Esc and ×: thrown away, as before. A press outside does nothing.
      onOpenChange={(next) => {
        if (!next) voice.cancel();
      }}
      disablePointerDismissal
    >
      <BaseDialog.Portal>
        <BaseDialog.Backdrop data-voice-backdrop="" className="fixed inset-0 z-40 bg-black/20 dark:bg-black/60" />
        <BaseDialog.Popup
          ref={popupRef}
          id={voice.dialogId}
          data-voice-dialog=""
          data-voice-state={shown.kind}
          initialFocus={primary}
          finalFocus={finalFocus}
          className={desktop ? CENTRED : SHEET}
        >
          <div className={cn("flex shrink-0 items-center justify-between gap-2 border-b border-border px-3", desktop ? "min-h-9" : "min-h-11")}>
            <BaseDialog.Title className="min-w-0 py-1.5 text-sm font-semibold break-words text-fg">{t("voice input")}</BaseDialog.Title>
            <BaseDialog.Close
              data-voice-cancel=""
              title={cancelLabel}
              aria-label={cancelLabel}
              // A transcript held back for an input method is dropped as × goes
              // down, before the press ends the composition and lets it in. The
              // main button only: a right press opens the menu and cancels nothing.
              onPointerDown={(e) => {
                if (e.button === 0) voice.dropHeld();
              }}
              className={cn("flex shrink-0 items-center justify-center text-muted hover:bg-hover hover:text-fg", desktop ? "size-5" : "size-9")}
            >
              <XIcon className={desktop ? "size-3.5" : "size-4"} />
            </BaseDialog.Close>
          </div>
          <div className="flex flex-col gap-3 p-3">
            {failed ? (
              <Failure state={shown} voice={voice} />
            ) : (
              <>
                <StatusLine state={shown} />
                <VoiceWaveform levels={voice.levels} live={shown.kind === "recording"} />
                <Hint state={shown} />
              </>
            )}
            <div className="flex gap-2">
              {failed && (
                <button key="close" type="button" data-voice-close="" onClick={() => voice.cancel()} className={SECONDARY}>
                  {t("close")}
                </button>
              )}
              <button
                key="primary"
                ref={primary}
                type="button"
                {...(failed ? { "data-voice-again": "" } : { "data-voice-stop": "" })}
                aria-disabled={busy || undefined}
                aria-busy={busy || undefined}
                onClick={() => {
                  if (busy) return;
                  voice.press();
                }}
                className={PRIMARY}
              >
                {failed ? (
                  shown.kind === "denied" ? t("try again") : t("record again")
                ) : shown.kind === "transcribing" ? (
                  <>
                    <CircleNotchIcon className="animate-spin" />
                    {t("transcribing…")}
                  </>
                ) : (
                  <>
                    <StopIcon />
                    {t("stop and transcribe")}
                  </>
                )}
              </button>
            </div>
          </div>
        </BaseDialog.Popup>
      </BaseDialog.Portal>
    </BaseDialog.Root>
  );
}
