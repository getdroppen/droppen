import type { components } from "@/api/schema";
import { useMutation } from "@tanstack/react-query";
import { ArrowClockwiseIcon, CheckIcon, CircleNotchIcon, ClockIcon, LightningIcon, XIcon } from "@phosphor-icons/react";
import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { ApiError, errorText } from "@/api/errors";
import { requestConfirm } from "@/components/confirm-dialog";
import { LiveDot } from "@/components/live-dot";
import { resolveModel } from "@/features/sessions/composer-controls";
import { userTextKind } from "@/features/sessions/cross-session";
import { QueuedPeerLine, QueuedReceiptLine } from "@/features/sessions/peer-message";
import {
  QUEUE_LIST_FADE_CLASS,
  QUEUE_LIST_HEADER_CLASS,
  QUEUE_LIST_SCROLLER_CLASS,
  useVerticalScrollCue,
} from "@/features/sessions/queue-scroll";
import { ReceiptBadge } from "@/features/sessions/receipt-badge";
import {
  SEND_TIMEOUT_MS,
  receiptState,
  thrownFailure,
  timeoutSignal,
  type DeliveryState,
  type MessageReceipt,
} from "@/features/sessions/send-receipts";
import {
  queuedMessagesOf,
  type QueuedMessage,
  type ResidentInfo,
} from "@/features/sessions/session-activity";
import { formatSessionNotice } from "@/features/sessions/session-notices";
import { cn } from "@/lib/cn";
import { useApi, useMachine } from "@/lib/machines/context";
import { sessionKey } from "@/lib/machines/key";

/** How long the post-restart confirmation stays in place after the parked row leaves the queue. */
export const RESTART_SUCCESS_NOTICE_MS = 4_000;

/** A sentence about the last queue action, kept until the next one or its timer. */
export interface QueueNotice {
  /** `ok` is a restart sent; `info` is a consequence worth knowing; `warn` is still in progress; `danger` is a refusal. */
  tone: "ok" | "info" | "warn" | "danger";
  text: string;
  /**
   * The queued message the sentence is about. Once that message has left the
   * queue — it started, so "it runs next" is no longer news — the sentence goes
   * with it. Omitted for notices that outlive the row (such as post-restart
   * confirmation or a restart timeout).
   */
  qid?: string;
  /** Row id this notice belongs to; rendered directly under that parked row while present. */
  rowId?: string;
  /** Render in body sans font rather than monospace (e.g. restart failures). */
  sans?: boolean;
}

/** Existing frontend settings snapshot used to explain why a parked head requires a restart. */
export interface ParkedSettingsSnapshot {
  cli: components["schemas"]["CliChoice"] | undefined;
  picked: {
    activeModel: components["schemas"]["ModelInfo"];
    activeEffort: string | null;
    activePermission: string | null;
    models: components["schemas"]["ModelInfo"][];
  };
}

/** `notice`, unless the message it is about has already left the queue. */
export function noticeInForce(notice: QueueNotice | null, messages: readonly { id: string }[]): QueueNotice | null {
  if (!notice?.qid) return notice;
  return messages.some((message) => message.id === notice.qid) ? notice : null;
}

/**
 * Snapshot of the resident fields relevant to a parked restart. Used to keep
 * the restart button locked after a 30s timeout until the parked row disappears
 * or the session's live state actually changes.
 */
export function parkedStateSignature(
  resident: ResidentInfo | null,
  messages: readonly QueuedMessage[],
): string {
  if (!resident) return "none";
  const queueSig = messages.map((m) => `${m.id}:${m.steered ? 1 : 0}`).join(",");
  return `${resident.phase}|${resident.awaitingBackground ? 1 : 0}|${resident.background}|${resident.scheduled ?? 0}|${queueSig}`;
}

/**
 * Where a queued row is, by the receipt its queue id carries.
 *
 * A row with no receipt was sent by a client that did not name it, and being
 * in the server's queue is all that can be said of it: delivered. A claude row
 * that was steered is in the CLI's stdin, which is handed over.
 */
export function queuedRowState(
  message: QueuedMessage,
  receipts: readonly MessageReceipt[] | undefined,
  source: components["schemas"]["Source"],
): DeliveryState {
  const receipt = receipts?.find((candidate) => candidate.qid === message.id);
  if (receipt) return receiptState(receipt.status);
  return message.steered && source === "claude" ? "executed" : "delivered";
}

type TranslateFn = (key: string, opts?: Record<string, unknown>) => string;

/**
 * Best-effort summary of which setting changed between the running process
 * (or last turn's CLI choice) and the composer's current selection.
 */
export function describeParkedSettingsDiff(
  source: components["schemas"]["Source"],
  settings: ParkedSettingsSnapshot | undefined,
  t: TranslateFn,
  residentPermission?: string | null,
): string | null {
  const cli = settings?.cli;
  const picked = settings?.picked;
  if (!picked) return null;

  const diffs: string[] = [];
  const runningPermission = residentPermission ?? cli?.permission ?? null;
  if (runningPermission && picked.activePermission && runningPermission !== picked.activePermission) {
    diffs.push(t("permission {{from}} → {{to}}", { from: runningPermission, to: picked.activePermission }));
  }
  if (cli?.model && picked.activeModel.id) {
    if (source === "claude" || source === "codex") {
      const running = picked.models.length
        ? resolveModel(picked.models, cli.model, source).active
        : { id: cli.model, label: null };
      if (
        running.id !== picked.activeModel.id &&
        cli.model !== picked.activeModel.id &&
        cli.model !== picked.activeModel.label
      ) {
        const from = running.label ?? running.id;
        const to = picked.activeModel.label ?? picked.activeModel.id;
        if (from !== to) diffs.push(t("model {{from}} → {{to}}", { from, to }));
      }
    } else if (cli.model !== picked.activeModel.id) {
      diffs.push(t("model {{from}} → {{to}}", { from: cli.model, to: picked.activeModel.label ?? picked.activeModel.id }));
    }
  }
  if (cli?.effort && picked.activeEffort && cli.effort !== picked.activeEffort) {
    diffs.push(t("effort {{from}} → {{to}}", { from: cli.effort, to: picked.activeEffort }));
  }
  return diffs.length > 0 ? diffs.join(" · ") : null;
}

/** Directly visible explanation shown under a parked queue head. */
export function parkedReasonText(background: number, detail: string | null, t: TranslateFn): string {
  if (detail) {
    if (background <= 0) {
      return t(
        "This message uses different settings ({{detail}}), so the session needs a restart; waiting for a finishing subtask to wrap up — restarts automatically after a timeout.",
        { detail },
      );
    }
    if (background === 1) {
      return t(
        "This message uses different settings ({{detail}}), so the session needs a restart; waiting for 1 background task to finish — restarts automatically after a timeout.",
        { detail },
      );
    }
    return t(
      "This message uses different settings ({{detail}}), so the session needs a restart; waiting for {{n}} background tasks to finish — restarts automatically after a timeout.",
      { detail, n: background },
    );
  }
  if (background <= 0) {
    return t(
      "This message uses different settings, so the session needs a restart; waiting for a finishing subtask to wrap up — restarts automatically after a timeout.",
    );
  }
  if (background === 1) {
    return t(
      "This message uses different settings, so the session needs a restart; waiting for 1 background task to finish — restarts automatically after a timeout.",
    );
  }
  return t(
    "This message uses different settings, so the session needs a restart; waiting for {{n}} background tasks to finish — restarts automatically after a timeout.",
    { n: background },
  );
}

/**
 * Confirmation copy naming exact live counts: background tasks and, only when
 * present (`resident.scheduled > 0`), session-scoped scheduled tasks.
 */
export function restartConfirmMessage(background: number, scheduled: number, t: TranslateFn): string {
  const bg = Math.max(0, background);
  const sched = Math.max(0, scheduled);
  if (bg > 0 && sched > 0) {
    if (bg === 1 && sched === 1) {
      return t(
        "This message needs different settings, so the session has to restart. That kills the 1 background task and 1 scheduled task it is still minding. Restart now?",
      );
    }
    if (bg === 1) {
      return t(
        "This message needs different settings, so the session has to restart. That kills the 1 background task and {{scheduled}} scheduled tasks it is still minding. Restart now?",
        { scheduled: sched },
      );
    }
    if (sched === 1) {
      return t(
        "This message needs different settings, so the session has to restart. That kills the {{n}} background tasks and 1 scheduled task it is still minding. Restart now?",
        { n: bg },
      );
    }
    return t(
      "This message needs different settings, so the session has to restart. That kills the {{n}} background tasks and {{scheduled}} scheduled tasks it is still minding. Restart now?",
      { n: bg, scheduled: sched },
    );
  }
  if (bg > 0) {
    if (bg === 1) {
      return t(
        "This message needs different settings, so the session has to restart. That kills the 1 background task it is still minding. Restart now?",
      );
    }
    return t(
      "This message needs different settings, so the session has to restart. That kills the {{n}} background tasks it is still minding. Restart now?",
      { n: bg },
    );
  }
  if (sched > 0) {
    if (sched === 1) {
      return t(
        "This message needs different settings, so the session has to restart. That stops the finishing subtask and 1 scheduled task it is still minding. Restart now?",
      );
    }
    return t(
      "This message needs different settings, so the session has to restart. That stops the finishing subtask and {{scheduled}} scheduled tasks it is still minding. Restart now?",
      { scheduled: sched },
    );
  }
  return t(
    "This message needs different settings, so the session has to restart. That stops the finishing subtask it is still minding. Restart now?",
  );
}

/**
 * One queued message's text slot, matching the transcript's special handling
 * for `[Droppen]` notices, Droppen status receipts, and cross-session
 * envelopes while leaving ordinary typed messages untouched.
 */
function QueuedMessageText({ text }: { text: string }) {
  const { t } = useTranslation();
  const classified = userTextKind(text);

  if (classified.kind === "notice") {
    const rawHeadline = classified.text.split(/\r?\n/, 1)[0] ?? "";
    const headline = formatSessionNotice(rawHeadline, t);
    const full =
      classified.text.length > rawHeadline.length
        ? `${headline}${classified.text.slice(rawHeadline.length)}`
        : headline;
    return (
      <span
        data-queue-notice=""
        className="min-w-0 flex-1 truncate font-mono text-2xs text-faint"
        title={full}
      >
        {headline}
      </span>
    );
  }

  if (classified.kind === "status_receipt") {
    return <QueuedReceiptLine receipt={classified.receipt} subject={classified.subject} />;
  }

  if (classified.kind === "prose_receipt") {
    const isError = classified.event === "error" || classified.event === "exit";
    const signal = isError ? "danger" : undefined;
    const rawHeadline = classified.body.split(/\r?\n/, 1)[0] ?? "";
    const headline = formatSessionNotice(rawHeadline, t);
    return (
      <span
        data-status-receipt=""
        data-signal={signal}
        className={cn("min-w-0 flex-1 truncate font-mono text-2xs", isError ? "text-danger" : "text-faint")}
        title={classified.body}
      >
        {headline}
      </span>
    );
  }

  if (classified.kind === "peer") {
    return <QueuedPeerLine message={classified.message} />;
  }

  return (
    <span
      className="min-w-0 flex-1 truncate font-mono text-2xs text-muted"
      title={classified.text}
    >
      {classified.text}
    </span>
  );
}

/**
 * Whether the server queue header should show the "agent is busy — messages run
 * in order after this turn ends" explanation.
 *
 * Shown only while a resident turn is actively running and at least one
 * non-steered message is waiting in the server queue. Suppressed when all
 * queued rows are already steered (handed to the active turn or next turn),
 * when there is no resident, or whenever another state already explains the
 * wait: Claude's parked/awaitingBackground, agy rate-limit holding (where
 * `resident.phase` is `"idle"` even while `injection.state` stays `"running"`),
 * process `starting`, or a pending permission/question prompt.
 */
export function showQueueBusyHint(input: {
  messages: readonly Pick<QueuedMessage, "steered">[];
  resident: ResidentInfo | null;
  blockedByPrompt?: boolean;
}): boolean {
  if (input.blockedByPrompt) return false;
  if (!input.messages.some((message) => !message.steered)) return false;
  const resident = input.resident;
  if (!resident || resident.phase !== "working") return false;
  if (resident.awaitingBackground || resident.asking) return false;
  return true;
}

/**
 * The messages the *server* is holding for this session.
 *
 * Distinct from the composer's local queue in every way that matters: these
 * have been accepted, they survive this tab closing, and they will run whether
 * or not anyone is watching. Until the queue routes existed they were also
 * completely opaque — `resident.queued` said "3" and nothing said which three,
 * so a user who queued the wrong message behind a half-hour turn could neither
 * read it back nor take it out.
 *
 * Presentational, so it can be rendered without a query client; the container
 * below owns the two routes.
 */
export function ServerQueueList({
  source = "claude",
  messages,
  busyHint = false,
  pendingId,
  pendingAction,
  groupBusy = false,
  restartId,
  parkedReason,
  notice,
  receipts,
  onSteer,
  onDrop,
}: {
  source?: components["schemas"]["Source"];
  messages: readonly QueuedMessage[];
  /** True while the agent is actively busy with the current turn (not parked/holding/starting/prompting). */
  busyHint?: boolean;
  /** The session's receipts, which say where each named row is. */
  receipts?: readonly MessageReceipt[];
  /** The message whose route call is in flight (or locked after restart timeout); its buttons go dead. */
  pendingId: string | null;
  /** Which route action is in flight for `pendingId` so a drop does not render as a restart. */
  pendingAction?: "restart" | "steer" | "drop" | null;
  /** True while any queue mutation is in flight so sibling rows stay locked until it settles. */
  groupBusy?: boolean;
  /**
   * The message whose action would *restart* the session rather than deliver it.
   *
   * The parked head of a settings change: it needs a process this one is not,
   * so the server answers the press by replacing the process — killing whatever
   * background work held it up. Different act, different button; see
   * [`parkedHead`] for how it is found.
   */
  restartId: string | null;
  /** Directly visible reason displayed under the parked head row. */
  parkedReason?: string | null;
  notice: QueueNotice | null;
  onSteer: (qid: string) => void;
  onDrop: (qid: string) => void;
}) {
  const { t } = useTranslation();
  const scrollerRef = useRef<HTMLDivElement>(null);
  const noticeRef = useRef<HTMLDivElement>(null);
  const active = messages.length > 0 || !!notice;
  const scrollCue = useVerticalScrollCue(scrollerRef, active);
  const noticeAttachedToParked =
    !!notice?.rowId &&
    messages.some((message) => message.id === notice.rowId && restartId === message.id && !message.steered);
  const bottomNotice = noticeAttachedToParked ? null : notice;
  const hasStickyNotice = !!bottomNotice && messages.length > 0;

  // Keep keyboard-focused and scrolled rows clear of the sticky bottom notice,
  // including when a longer notice wraps past the `scroll-pb-8` baseline.
  useEffect(() => {
    const scroller = scrollerRef.current;
    const noticeEl = noticeRef.current;
    if (!scroller || !hasStickyNotice || !noticeEl) {
      if (scroller) scroller.style.scrollPaddingBottom = "";
      return;
    }
    const sync = () => {
      const h = noticeEl.offsetHeight;
      scroller.style.scrollPaddingBottom = h > 0 ? `${h}px` : "";
    };
    sync();
    if (typeof ResizeObserver === "undefined") {
      return () => {
        scroller.style.scrollPaddingBottom = "";
      };
    }
    const observer = new ResizeObserver(sync);
    observer.observe(noticeEl);
    return () => {
      observer.disconnect();
      scroller.style.scrollPaddingBottom = "";
    };
  }, [hasStickyNotice]);

  if (!active) return null;

  const showBusyHint = busyHint && !restartId && messages.some((message) => !message.steered);

  return (
    <div className="relative border-b border-border">
      <div
        ref={scrollerRef}
        data-server-queue=""
        className={cn(QUEUE_LIST_SCROLLER_CLASS, hasStickyNotice && "scroll-pb-8")}
      >
        {messages.length > 0 && (
          <div
            data-server-queue-header=""
            className={cn(
              QUEUE_LIST_HEADER_CLASS,
              showBusyHint && "flex flex-wrap items-baseline gap-x-2 gap-y-0.5",
              scrollCue.top ? "border-border" : "border-transparent",
            )}
          >
            <span>{t("queued in the session ({{n}})", { n: messages.length })}</span>
            {showBusyHint && (
              <span data-queue-busy-hint="" className="text-muted">
                {t("agent is busy — messages run in order after this turn ends")}
              </span>
            )}
          </div>
        )}
        {messages.map((message, i) => {
          const busy = pendingId === message.id;
          const disabled = busy || groupBusy;
          const restarts = restartId === message.id;
          if (restarts && !message.steered) {
            const restarting = busy && pendingAction !== "drop";
            const rowNotice = notice?.rowId === message.id ? notice : null;
            const activeReason = restarting
              ? t("restarting — the session is coming back under the settings this message asked for")
              : parkedReason;
            return (
              <div key={message.id} data-queue-row="parked" className="px-3 py-1.5">
                <div className="flex flex-wrap items-center gap-x-2 gap-y-1.5">
                  <div className="flex min-w-[10rem] flex-1 items-center gap-1.5">
                    <span className="shrink-0 font-mono text-2xs text-faint">#{i + 1}</span>
                    <QueuedMessageText text={message.text} />
                  </div>
                  <div className="ml-auto flex max-w-full shrink-0 flex-wrap items-center justify-end gap-1.5">
                    {!restarting && (
                      <span
                        data-parked-status=""
                        data-signal="waiting"
                        className="inline-flex shrink-0 items-center gap-1 font-mono text-2xs text-warn-fg"
                      >
                        <ClockIcon className="size-3 shrink-0" />
                        {t("waiting on background")}
                      </span>
                    )}
                    {source !== "acp" && source !== "agy" && (
                      <button
                        type="button"
                        disabled={disabled}
                        aria-busy={restarting || undefined}
                        data-queue-restart=""
                        data-signal="warn"
                        title={t("restart the session now and send this message")}
                        onClick={() => onSteer(message.id)}
                        className="flex h-6 shrink-0 items-center gap-1.5 rounded-sm border border-border-strong bg-bg px-2 font-sans text-2xs font-medium text-warn-fg hover:bg-hover disabled:opacity-60 pointer-coarse:h-9 pointer-coarse:px-2.5"
                      >
                        {restarting ? (
                          <>
                            <LiveDot />
                            {t("Restarting…")}
                          </>
                        ) : (
                          <>
                            <ArrowClockwiseIcon className="size-3 shrink-0" />
                            {t("Restart & send")}
                          </>
                        )}
                      </button>
                    )}
                    <button
                      type="button"
                      disabled={disabled}
                      title={t("remove from queue")}
                      aria-label={t("remove from queue")}
                      onClick={() => onDrop(message.id)}
                      data-signal="failed"
                      className="flex size-6 shrink-0 items-center justify-center rounded-sm text-muted hover:bg-hover hover:text-danger disabled:opacity-40 pointer-coarse:size-9"
                    >
                      <XIcon className="size-3" />
                    </button>
                  </div>
                </div>
                {activeReason && (
                  <div
                    data-parked-reason=""
                    data-signal="waiting"
                    className="mt-1.5 pl-2.5 font-mono text-2xs leading-4 text-warn-fg shadow-[inset_2px_0_0_var(--color-warn)]"
                  >
                    {activeReason}
                  </div>
                )}
                {rowNotice && (
                  <div
                    role="status"
                    data-queue-notice-banner={rowNotice.tone}
                    data-signal={rowNotice.tone === "danger" ? "failed" : rowNotice.tone === "ok" ? "ok" : "warn"}
                    className={cn(
                      "mt-1 leading-4",
                      rowNotice.sans ? "font-sans text-xs" : "font-mono text-2xs",
                      rowNotice.tone === "danger"
                        ? "text-danger"
                        : rowNotice.tone === "ok"
                          ? "text-ok"
                          : "text-warn-fg",
                    )}
                  >
                    {rowNotice.text}
                  </div>
                )}
              </div>
            );
          }

          return (
            <div key={message.id} data-queue-row="queued" className="flex items-center gap-1.5 px-3 py-1">
              <span className="shrink-0 font-mono text-2xs text-faint">#{i + 1}</span>
              <QueuedMessageText text={message.text} />
              <ReceiptBadge state={queuedRowState(message, receipts, source)} />
              {message.steered ? (
                // Past the point of being taken back: it is in claude's stdin,
                // and both routes answer 409 for it. Saying so beats offering
                // two buttons whose only outcome is an error.
                <span
                  className="shrink-0 px-1.5 py-0.5 font-mono text-2xs text-fg shadow-[inset_0_0_0_1px_var(--color-border-strong)]"
                  title={source === "codex" ? t("awaiting Codex acknowledgement") : t("already handed to the CLI; it runs as the next turn")}
                >
                  {source === "codex" ? t("awaiting Codex acknowledgement") : t("delivered — waiting to start")}
                </span>
              ) : (
                <>
                  {/* ACP agents (including Antigravity) take the next message only when the turn in flight ends. */}
                  {source !== "acp" && source !== "agy" && (
                    <button
                      type="button"
                      disabled={disabled}
                      title={
                        source === "codex"
                          ? t("steer into the active Codex turn")
                          : t("deliver now, ahead of the turn in flight")
                      }
                      onClick={() => onSteer(message.id)}
                      className="flex size-5 shrink-0 items-center justify-center rounded-sm text-accent hover:bg-hover disabled:opacity-40"
                    >
                      {busy ? (
                        <CircleNotchIcon className="size-3 animate-spin" />
                      ) : (
                        <LightningIcon className="size-3" />
                      )}
                    </button>
                  )}
                  <button
                    type="button"
                    disabled={disabled}
                    title={t("remove from queue")}
                    onClick={() => onDrop(message.id)}
                    data-signal="failed"
                    className="flex size-5 shrink-0 items-center justify-center rounded-sm text-muted hover:bg-hover hover:text-danger disabled:opacity-40"
                  >
                    <XIcon className="size-3" />
                  </button>
                </>
              )}
            </div>
          );
        })}
        {bottomNotice && (
          <div
            ref={noticeRef}
            role="status"
            data-queue-notice-banner={bottomNotice.tone}
            data-signal={bottomNotice.tone === "danger" ? "failed" : bottomNotice.tone === "ok" ? "ok" : "warn"}
            className={cn(
              "flex items-center gap-1.5 bg-panel px-3 leading-4",
              bottomNotice.sans ? "font-sans text-xs" : "font-mono text-2xs",
              messages.length === 0 ? "py-1.5" : "sticky bottom-0 z-10 border-t py-1.5",
              messages.length > 0 && (scrollCue.bottom ? "border-border" : "border-transparent"),
              bottomNotice.tone === "danger"
                ? "text-danger"
                : bottomNotice.tone === "ok"
                  ? "text-ok"
                  : "text-warn-fg",
            )}
          >
            {bottomNotice.tone === "ok" && <CheckIcon className="size-3 shrink-0" />}
            <span>{bottomNotice.text}</span>
          </div>
        )}
      </div>
      {scrollCue.bottom && !bottomNotice && (
        <span aria-hidden="true" data-server-queue-fade="" className={QUEUE_LIST_FADE_CLASS} />
      )}
    </div>
  );
}

/** The restart steer request timed out before the server answered; not a refusal. */
export class QueueRestartTimeout extends Error {
  constructor() {
    super("restart request timed out");
    this.name = "QueueRestartTimeout";
  }
}

/**
 * What a refusal or timeout from the two queue routes means to the user.
 *
 * The status is the whole distinction. `404` is a race the user lost by two
 * seconds — the message left the queue because it *started* — and the honest
 * response is to say so and re-read the state rather than to report an error.
 * `QueueRestartTimeout` is a restart that took longer than the request timeout:
 * still in progress rather than failed. `409` is the server declining for a
 * reason it wrote out in full (already steered, or wants a process the running
 * one is not), so its sentence is shown as-is; inventing a second wording for
 * it here is how the UI ends up disagreeing with the server about why
 * something did not happen.
 */
export function queueFailureNotice(
  error: unknown,
  t: TranslateFn,
  opts?: { restart?: boolean; rowId?: string },
): QueueNotice {
  if (error instanceof QueueRefusal && error.status === 404) {
    return { tone: "info", text: t("that message has already started — it is out of the queue") };
  }
  if (error instanceof QueueRestartTimeout) {
    return {
      tone: "warn",
      rowId: opts?.rowId,
      text: t("Still restarting — check the session status"),
    };
  }
  if (opts?.restart) {
    return {
      tone: "danger",
      // Bound to the parked row's qid so it clears automatically if the row
      // later leaves the queue (e.g. background tasks finish or server restarts).
      qid: opts.rowId,
      rowId: opts.rowId,
      sans: true,
      text: t("Restart failed: {{reason}}", { reason: errorText(error) }),
    };
  }
  return { tone: "danger", text: errorText(error) };
}

/**
 * The queued message a park is waiting on, if this session is parked.
 *
 * `awaitingBackground` says a settings change is at the head of the *server's*
 * queue waiting for claude's background work to end — up to half an hour — and
 * the row lists steered messages first, then the queue in order. So the parked
 * message is the first one not yet handed over, and it is the only one whose
 * action costs anything: every other queued message fits the running process
 * and is delivered into it exactly as before.
 */
export function parkedHead(
  resident: ResidentInfo | null,
  messages: readonly QueuedMessage[],
): string | null {
  if (!resident?.awaitingBackground) return null;
  return messages.find((message) => !message.steered)?.id ?? null;
}

/** An [`ApiError`] that remembers which refusal it was. */
export class QueueRefusal extends ApiError {
  readonly status: number;
  constructor(status: number, body: unknown) {
    super(body);
    this.name = "QueueRefusal";
    this.status = status;
  }
}

/** The queue routes, wired to the list above. */
export function ServerQueue({
  source,
  id,
  resident,
  receipts,
  settings,
  blockedByPrompt = false,
  onChanged,
  onDropped,
}: {
  source: components["schemas"]["Source"];
  id: string;
  resident: ResidentInfo | null;
  /** The session's message receipts, from its state. */
  receipts?: readonly MessageReceipt[];
  /** Existing frontend choice data for naming what changed on a parked head. */
  settings?: ParkedSettingsSnapshot;
  /** True when a pending tool permission or user question already explains the wait. */
  blockedByPrompt?: boolean;
  /**
   * Re-read the session's state after a route said yes (or timed out).
   *
   * The resident publishes its new queue immediately, but the socket's state
   * frame is on a two-second tick — long enough that a chip you just removed
   * sits there looking like a click that did nothing.
   */
  onChanged: () => void;
  /** A removed message must not become an awaiting-transcript receipt. */
  onDropped?: (qid: string) => void;
}) {
  const api = useApi();
  const { t } = useTranslation();
  const messages = queuedMessagesOf(resident);
  const restartId = parkedHead(resident, messages);
  const busyHint = showQueueBusyHint({ messages, resident, blockedByPrompt });
  const stateSig = parkedStateSignature(resident, messages);
  const latestSigRef = useRef(stateSig);
  latestSigRef.current = stateSig;

  const parkedReason = restartId
    ? parkedReasonText(
        resident?.background ?? 0,
        describeParkedSettingsDiff(source, settings, t, resident?.permissionMode),
        t,
      )
    : null;
  // The panel stays mounted when the view moves to another session, so a
  // notice remembers whose it is — on which device too — and is not shown
  // anywhere else.
  const session = sessionKey({ machine: useMachine(), source, id });
  const mountedRef = useRef(true);
  const inFlightRef = useRef(false);
  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const [held, setHeld] = useState<{ session: string; notice: QueueNotice; autoClearMs?: number } | null>(null);
  const [timedOutLock, setTimedOutLock] = useState<{
    session: string;
    qid: string;
    signature: string;
  } | null>(null);

  useEffect(() => {
    if (!held?.autoClearMs || held.autoClearMs <= 0) return;
    const timer = setTimeout(() => {
      setHeld((current) => (current === held ? null : current));
    }, held.autoClearMs);
    return () => clearTimeout(timer);
  }, [held]);

  const lockActive =
    timedOutLock !== null &&
    timedOutLock.session === session &&
    timedOutLock.qid === restartId &&
    timedOutLock.signature === stateSig;

  // Release the post-timeout lock (and its "still restarting" notice) once the
  // parked row leaves or the session's live state changes.
  useEffect(() => {
    if (!timedOutLock || timedOutLock.session !== session || lockActive) return;
    const lockedQid = timedOutLock.qid;
    setTimedOutLock(null);
    setHeld((current) =>
      current && current.session === session && current.notice.tone === "warn" && current.notice.rowId === lockedQid
        ? null
        : current,
    );
  }, [lockActive, session, timedOutLock]);

  const notice = held?.session === session ? noticeInForce(held.notice, messages) : null;
  const setNotice = (next: QueueNotice | null, at: string = session, autoClearMs?: number) => {
    if (!mountedRef.current) return;
    setHeld(next ? { session: at, notice: next, autoClearMs } : null);
  };

  const act = useMutation({
    // As the composer's: a steer or a drop goes now, never later on its own.
    networkMode: "always",
    mutationFn: async ({ qid, steer, restart }: { qid: string; steer: boolean; restart?: boolean; session: string }) => {
      const params = { path: { source, id, qid } };
      let res;
      try {
        res = steer
          ? await api.POST("/api/sessions/{source}/{id}/queue/{qid}/steer", {
              params,
              signal: timeoutSignal(SEND_TIMEOUT_MS),
            })
          : await api.DELETE("/api/sessions/{source}/{id}/queue/{qid}", { params });
      } catch (error) {
        if (restart && thrownFailure(error).kind === "timeout") {
          throw new QueueRestartTimeout();
        }
        throw error;
      }
      if (res.error) throw new QueueRefusal(res.response.status, res.error);
    },
    onSuccess: (_data, { qid, steer, restart, session: at }) => {
      if (!steer) {
        // Notify the session-scoped delivery store even if the composer
        // unmounted while DELETE was in flight, so remounting cannot resurrect
        // a ghost "waiting for transcript" preview.
        onDropped?.(qid);
        if (mountedRef.current) setNotice(null, at);
        return;
      }
      if (!mountedRef.current) return;
      if (restart) setTimedOutLock((current) => (current?.session === at && current.qid === qid ? null : current));
      if (restart) {
        // Timed, not bound to qid: the row leaves the queue on restart, so a
        // qid-bound notice would vanish before anyone sees it.
        setNotice({ tone: "ok", text: t("Restarted — message sent") }, at, RESTART_SUCCESS_NOTICE_MS);
        return;
      }
      setNotice({
        tone: "info",
        // Until the message starts: then "it runs next" has happened.
        qid,
        text:
          source === "codex"
            ? t("delivered into the active Codex turn")
            : // Stop ends the turn in flight and nothing else, so a steered
              // message survives it. Said once, at the moment it becomes true.
              t("delivered — it runs next; Stop ends the current turn but will not hold it back"),
      }, at);
    },
    onError: (error, { qid, restart, session: at }) => {
      if (!mountedRef.current) return;
      if (restart && error instanceof QueueRestartTimeout) {
        setTimedOutLock({ session: at, qid, signature: latestSigRef.current });
      }
      setNotice(queueFailureNotice(error, t, { restart, rowId: restart ? qid : undefined }), at);
    },
    // Whichever way it went, the queue this client is drawing is now at least
    // one event out of date — a 404 or timeout says so outright.
    onSettled: () => {
      inFlightRef.current = false;
      if (mountedRef.current) onChanged();
    },
  });

  const activePendingId =
    act.isPending && act.variables?.session === session
      ? act.variables.qid
      : lockActive
        ? timedOutLock.qid
        : null;
  const activePendingAction: "restart" | "steer" | "drop" | null =
    act.isPending && act.variables?.session === session
      ? act.variables.steer
        ? act.variables.restart
          ? "restart"
          : "steer"
        : "drop"
      : lockActive
        ? "restart"
        : null;

  if (messages.length === 0 && !notice) return null;
  const rowBlocked = (qid: string) =>
    inFlightRef.current || act.isPending || (lockActive && qid === timedOutLock.qid);
  return (
    <ServerQueueList
      source={source}
      messages={messages}
      busyHint={busyHint}
      pendingId={activePendingId}
      pendingAction={activePendingAction}
      groupBusy={act.isPending}
      restartId={restartId}
      parkedReason={parkedReason}
      notice={notice}
      receipts={receipts}
      onSteer={async (qid) => {
        if (rowBlocked(qid)) return;
        const restart = qid === restartId;
        // The one press in this panel that destroys something. The server will
        // do it without arguing — that is the fix for a park with no way out —
        // so the question has to be asked here, and it has to name the cost.
        if (restart) {
          const ask = restartConfirmMessage(resident?.background ?? 0, resident?.scheduled ?? 0, t);
          // In the app's own dialog: the macOS app's webview answers `window.confirm` with no, unseen.
          if (!(await requestConfirm(ask, { title: t("Restart & send"), confirmLabel: t("restart"), danger: true }))) return;
          if (rowBlocked(qid)) return;
        }
        inFlightRef.current = true;
        setNotice(null);
        act.mutate({ qid, steer: true, restart, session });
      }}
      onDrop={(qid) => {
        if (rowBlocked(qid)) return;
        inFlightRef.current = true;
        setNotice(null);
        act.mutate({ qid, steer: false, session });
      }}
    />
  );
}
