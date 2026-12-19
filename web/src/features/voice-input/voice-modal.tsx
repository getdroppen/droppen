/*
 * The recording modal. Pressing the microphone opens it and starts
 * recording: a centred dialog on a desktop, a sheet from the bottom edge on
 * a phone (< 768px), with the app's dialog surface (`pop`, a 1px
 * `border-pop` line, `md` corners, the popover elevation). It shows the live
 * waveform (`voice-waveform.tsx`) and the time (two minutes at most), and
 * two 44px buttons: "cancel", and the larger "stop and transcribe", which
 * has the focus, so Enter or Space stops. Cancel, Esc and × throw the
 * recording away, as before. A press outside does not close it: a stray tap
 * must not lose a recording.
 *
 * Asking for the microphone and transcribing stay in it, with "cancel". A
 * failure says why, with "close" and "record again"; the message in the
 * composer is never touched. Once the text is in, it closes, and the focus
 * goes back to the field, after what went in (the composer's `finalFocus`).
 */
import { Dialog as BaseDialog } from "@base-ui/react/dialog";
import { CircleNotchIcon, MicrophoneSlashIcon, StopIcon, WarningCircleIcon, XIcon } from "@phosphor-icons/react";
import { useContext, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { useMediaQuery } from "usehooks-ts";
import { useMachineNavigate } from "@/app/machine-route";
import { LiveDot } from "@/components/live-dot";
import { buttonVariants } from "@/components/ui/button";
import { cn } from "@/lib/cn";
import { isImeKeydown } from "@/lib/ime";
import { PortalHost } from "@/lib/portal-host";
import { holdView } from "@/lib/view-hold";
import { MAX_RECORDING_MS, type VoiceState } from "./recorder";
import type { VoiceInput } from "./use-voice-input";
import { recordingClock, SETTINGS_CODES, voiceDeniedText, voiceFailureText } from "./voice-text";
import { VoiceWaveform } from "./voice-waveform";

/** The shared dialog's place and surface (`components/ui/dialog.tsx`). */
const CENTRED =
  "fixed top-[calc(50%+env(safe-area-inset-top,0px)/2)] left-1/2 z-50 max-h-[calc(100dvh-2rem-env(safe-area-inset-top,0px))] w-[min(26rem,calc(100vw-2rem))] -translate-x-1/2 -translate-y-1/2 overflow-y-auto rounded-md border border-border-pop bg-pop shadow-popover outline-none";
/** The phone's bottom sheet (`components/ui/bottom-sheet.tsx`). */
const SHEET =
  "popup-motion fixed inset-x-0 bottom-0 z-50 flex max-h-[70dvh] flex-col overflow-y-auto rounded-t-md border-t border-border-pop bg-pop pb-safe px-safe shadow-popover outline-none";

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

/** What the modal says on its first line: the state, and the time while recording. */
function StatusLine({ state }: { state: VoiceState }) {
  const { t } = useTranslation();
  const elapsed = useElapsed(state.kind === "recording" ? state.since : null);
  if (state.kind === "recording") {
    return (
      <div className="flex items-center gap-2">
        <span data-signal="ok" className="flex shrink-0">
          <LiveDot className="bg-ok" />
        </span>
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
      <p data-voice-ending="" data-signal="warn" className="text-xs text-warn-fg">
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
  const host = useContext(PortalHost);
  const { state } = voice;
  const open = state.kind !== "idle";
  // While it is open, no chord splits a pane, opens another view or searches
  // behind it: the composer a transcription goes into stays where it is.
  useEffect(() => (open ? holdView() : undefined), [open]);
  // While it closes, it goes on showing what it showed.
  const lastRef = useRef<Exclude<VoiceState, { kind: "idle" }>>({ kind: "starting" });
  if (state.kind !== "idle") lastRef.current = state;
  const shown = lastRef.current;
  const failed = shown.kind === "error" || shown.kind === "denied";
  const showPrimary = !failed || voice.visible;
  const busy = shown.kind === "starting" || shown.kind === "transcribing";
  // Safari does not focus a button it presses: after stop or record again the
  // focus is left on the modal's box, where Enter and Space do nothing. A
  // failure, and a recording begun again, give it to the primary button (or
  // close when no provider is available to retry); a control the reader moved
  // to keeps it.
  useEffect(() => {
    if (shown.kind !== "recording" && shown.kind !== "error" && shown.kind !== "denied") return;
    const button = primary.current;
    const at = document.activeElement;
    if (button && (at === null || at === document.body || at === button.closest("[data-voice-dialog]"))) button.focus({ preventScroll: true });
  }, [shown.kind, showPrimary]);
  const cancelLabel = shown.kind === "transcribing" ? t("cancel transcription (Esc)") : failed ? t("close") : t("cancel recording (Esc)");
  return (
    <BaseDialog.Root
      open={open}
      // Esc and ×: thrown away, as before. A press outside does nothing. The
      // input method's Esc closes its candidates, not this (`isImeKeydown`).
      onOpenChange={(next, details) => {
        if (!next && details.reason === "escape-key" && isImeKeydown(details.event)) {
          details.cancel();
          return;
        }
        if (!next) voice.cancel();
      }}
      disablePointerDismissal
    >
      <BaseDialog.Portal container={host ?? undefined}>
        <BaseDialog.Backdrop data-voice-backdrop="" className="fixed inset-0 z-40 bg-black/20 dark:bg-black/60" />
        <BaseDialog.Popup
          ref={popupRef}
          id={voice.dialogId}
          data-voice-dialog=""
          data-voice-state={shown.kind}
          data-voice-recording={shown.kind === "starting" || shown.kind === "recording" ? "true" : undefined}
          data-voice-transcribing={shown.kind === "transcribing" ? "true" : undefined}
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
              className={cn("flex shrink-0 items-center justify-center rounded-sm text-muted hover:bg-hover hover:text-fg", desktop ? "size-5" : "size-9")}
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
              {failed ? (
                <button
                  key="close"
                  ref={showPrimary ? undefined : primary}
                  type="button"
                  data-voice-close=""
                  onClick={() => voice.cancel()}
                  className={cn(SECONDARY, !showPrimary && "flex-1")}
                >
                  {t("close")}
                </button>
              ) : (
                // Esc and × in a button: thrown away, the microphone let go, nothing sent or typed in.
                <button
                  key="discard"
                  type="button"
                  data-voice-discard=""
                  onPointerDown={(e) => {
                    if (e.button === 0) voice.dropHeld();
                  }}
                  onClick={() => voice.cancel()}
                  className={SECONDARY}
                >
                  {t("cancel")}
                </button>
              )}
              {showPrimary && (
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
              )}
            </div>
          </div>
        </BaseDialog.Popup>
      </BaseDialog.Portal>
    </BaseDialog.Root>
  );
}
