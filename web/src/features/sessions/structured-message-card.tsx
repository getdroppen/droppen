/*
 * Structured transcript cards for non-human user-role deliveries:
 *
 * - DecisionCard: `<decision …>…</decision>` owner decisions from dont-do
 * - CrossSessionCard: `<cross-session-message …>` peer envelopes
 * - StatusReceiptBar: `#743` automatic `kind="status"` receipts from Droppen
 *
 * Every card replaces the generic `"USER"` head with the actual sender label
 * (`from-name` from the envelope, or `"external delivery"` when no envelope is
 * present) and offers a "view raw" toggle to inspect the exact underlying text.
 */
import {
  ArrowSquareOutIcon,
  CaretRightIcon,
  CheckCircleIcon,
  ClockIcon,
  GavelIcon,
  GitBranchIcon,
  PaperPlaneTiltIcon,
  WarningCircleIcon,
} from "@phosphor-icons/react";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { Markdown } from "@/components/markdown";
import {
  structuredSenderLabel,
  type CrossSessionEnvelope,
  type DecisionReceipt,
  type StatusReceipt,
  type StructuredUserMessage,
} from "@/features/sessions/structured-messages";
import type { TranscriptItem } from "@/features/sessions/transcript-context";
import { cn } from "@/lib/cn";
import { formatExactTime, formatTime } from "@/lib/format";

/**
 * Sender header for structured deliveries — mirrors `MessageHead`'s layout
 * without `label-caps` so agent names like `k8s-configs-2e` or `dont-do`
 * keep their exact casing instead of shouting in ALL CAPS.
 */
function StructuredHead({
  sender,
  senderClassName,
  meta,
  timestamp,
}: {
  sender: string;
  senderClassName: string;
  meta: string | null;
  timestamp: string | null;
}) {
  return (
    <div className="mb-1 flex flex-wrap items-baseline gap-x-2 gap-y-0.5 font-mono text-[10px] leading-[14px]">
      <span data-label="" className={cn("shrink-0 font-semibold", senderClassName)}>
        {sender}
      </span>
      {meta && (
        <span className="min-w-0 break-words text-muted" title={meta}>
          {meta}
        </span>
      )}
      {timestamp && (
        <span className="ml-auto whitespace-nowrap tabular-nums text-faint">
          {formatTime(timestamp)}
        </span>
      )}
    </div>
  );
}

/** Collapsible raw-text viewer shared by all three structured message views. */
function RawToggle({
  raw,
  defaultOpen = false,
  compact = false,
}: {
  raw: string;
  defaultOpen?: boolean;
  compact?: boolean;
}) {
  const { t } = useTranslation();
  const [open, setOpen] = useState(defaultOpen);
  return (
    <div className={cn(compact ? "mt-1" : "mt-2 border-t border-border/60 pt-1.5")}>
      <button
        type="button"
        aria-expanded={open}
        onClick={() => setOpen((prev) => !prev)}
        className="inline-flex cursor-pointer items-center gap-1 font-mono text-[10px] text-faint hover:text-fg"
      >
        <CaretRightIcon className={cn("size-3 shrink-0 transition-transform", open && "rotate-90")} />
        <span>{open ? t("hide raw") : t("view raw")}</span>
      </button>
      {open && (
        <pre
          data-raw-source=""
          className="mt-1.5 max-h-64 overflow-auto border border-border bg-bg p-2 font-mono text-[11px] leading-4 whitespace-pre-wrap break-words text-muted"
        >
          {raw}
        </pre>
      )}
    </div>
  );
}

function formatDecisionTimestamp(iso: string): string {
  const exact = formatExactTime(iso);
  if (exact) return exact;
  return formatTime(iso) || iso;
}

/** Card for `<decision …>…</decision>` receipts from dont-do. */
export function DecisionCard({
  decision,
  timestamp,
  inBubble = false,
  defaultRawOpen = false,
}: {
  decision: DecisionReceipt;
  timestamp: string | null;
  inBubble?: boolean;
  defaultRawOpen?: boolean;
}) {
  const { t } = useTranslation();
  const senderLabel = structuredSenderLabel(decision, t("external delivery"));
  const answeredLabel = decision.answeredAt ? formatDecisionTimestamp(decision.answeredAt) : null;

  return (
    <div
      data-structured-message="decision"
      className={cn(inBubble ? "py-1" : "border-b border-border px-4 pt-2 pb-2.5 max-sm:px-3", !inBubble && "bg-raised/60")}
    >
      <StructuredHead
        sender={senderLabel}
        senderClassName="text-accent"
        meta={decision.envelope?.fromRef ?? null}
        timestamp={timestamp}
      />
      <div className="max-w-[48em] border border-border border-l-2 border-l-accent bg-bg px-3 py-2.5 max-sm:px-2.5 max-sm:py-2">
        <div className="flex flex-wrap items-center gap-x-2 gap-y-1 border-b border-border/70 pb-1.5">
          <span
            data-label=""
            className="inline-flex items-center gap-1 font-mono text-[10px] font-semibold text-accent"
          >
            <GavelIcon className="size-3 shrink-0" />
            <span>{t("dont-do · Owner decision")}</span>
          </span>
          {decision.issue && (
            <span className="border border-border-strong bg-raised px-1.5 py-px font-mono text-[10px] font-medium text-fg">
              {decision.issue}
            </span>
          )}
          {answeredLabel && (
            <span
              className="ml-auto inline-flex items-center gap-1 font-mono text-[10px] tabular-nums text-faint"
              title={decision.answeredAt ?? undefined}
            >
              <ClockIcon className="size-3 shrink-0" />
              <span>{t("answered {{time}}", { time: answeredLabel })}</span>
            </span>
          )}
        </div>

        {decision.question && (
          <div className="mt-2">
            <div className="mb-0.5 font-mono text-[10px] text-faint">{t("question")}</div>
            <div className="text-[13px] leading-[1.45] font-medium whitespace-pre-wrap break-words text-fg">
              {decision.question}
            </div>
          </div>
        )}

        {decision.choices.length > 0 && (
          <div className="mt-2">
            <div className="mb-1 font-mono text-[10px] text-faint">{t("selected option")}</div>
            <div className="flex flex-col gap-1">
              {decision.choices.map((choice, idx) => (
                <div
                  key={idx}
                  data-signal="ok"
                  className="flex min-w-0 items-start gap-1.5 border border-ok/35 bg-ok/8 px-2 py-1 text-[13px] leading-[1.4] text-fg"
                >
                  <CheckCircleIcon className="mt-0.5 size-3.5 shrink-0 text-ok" />
                  <span className="min-w-0 whitespace-pre-wrap break-words font-medium">{choice}</span>
                </div>
              ))}
            </div>
          </div>
        )}

        {decision.reply && (
          <div className="mt-2">
            <div className="mb-0.5 font-mono text-[10px] text-faint">{t("owner reply")}</div>
            <div className="border border-border bg-raised/50 px-2.5 py-1.5 text-[13px] leading-[1.5] whitespace-pre-wrap break-words text-fg">
              {decision.reply}
            </div>
          </div>
        )}

        {(decision.workerOrPr || decision.link || decision.rawLink) && (
          <div className="mt-2 flex flex-col gap-1 border-t border-border/60 pt-1.5 font-mono text-[11px] leading-4 text-muted">
            {decision.workerOrPr && (
              <div className="flex min-w-0 items-start gap-1.5">
                <GitBranchIcon className="mt-0.5 size-3 shrink-0 text-faint" />
                <span className="shrink-0 text-faint">{t("worker / PR")}:</span>
                <span className="min-w-0 break-words text-fg">{decision.workerOrPr}</span>
              </div>
            )}
            {decision.link ? (
              <div className="flex min-w-0 items-start gap-1.5">
                <ArrowSquareOutIcon className="mt-0.5 size-3 shrink-0 text-accent" />
                <a
                  href={decision.link}
                  target="_blank"
                  rel="noopener noreferrer"
                  className="min-w-0 break-all text-accent underline decoration-accent/50 underline-offset-2 hover:decoration-accent"
                >
                  {decision.link}
                </a>
              </div>
            ) : decision.rawLink ? (
              <div className="break-all text-faint">{decision.rawLink}</div>
            ) : null}
          </div>
        )}

        <RawToggle raw={decision.raw} defaultOpen={defaultRawOpen} />
      </div>
    </div>
  );
}

/** Card for `<cross-session-message …>` peer envelopes. */
export function CrossSessionCard({
  envelope,
  timestamp,
  inBubble = false,
  defaultRawOpen = false,
}: {
  envelope: CrossSessionEnvelope;
  timestamp: string | null;
  inBubble?: boolean;
  defaultRawOpen?: boolean;
}) {
  const { t } = useTranslation();
  const senderLabel = structuredSenderLabel(envelope, t("external delivery"));

  return (
    <div
      data-structured-message="cross-session"
      className={cn(inBubble ? "py-1" : "border-b border-border px-4 pt-2 pb-2.5 max-sm:px-3", !inBubble && "bg-raised/60")}
    >
      <StructuredHead
        sender={senderLabel}
        senderClassName="text-fg"
        meta={null}
        timestamp={timestamp}
      />
      <div className="max-w-[48em] border border-border bg-bg px-3 py-2 max-sm:px-2.5">
        <div className="mb-1.5 flex flex-wrap items-center gap-x-2 gap-y-1 border-b border-border/70 pb-1.5 font-mono text-[10px] text-muted">
          <span
            data-label=""
            className="inline-flex min-w-0 items-center gap-1 font-medium text-fg"
            title={envelope.fromName ?? undefined}
          >
            <PaperPlaneTiltIcon className="size-3 shrink-0 text-muted" />
            <span className="truncate">
              {envelope.fromName
                ? t("cross-session message from {{name}}", { name: envelope.fromName })
                : t("cross-session message")}
            </span>
          </span>
          {envelope.fromRef && (
            <span className="max-w-full truncate border border-border bg-raised px-1.5 py-px text-faint" title={envelope.fromRef}>
              {envelope.fromRef}
            </span>
          )}
          {envelope.hop && (
            <span className="shrink-0 border border-border px-1.5 py-px tabular-nums text-faint">
              {t("hop {{n}}", { n: envelope.hop })}
            </span>
          )}
          {envelope.permission && (
            <span className="shrink-0 border border-border px-1.5 py-px text-faint">
              {envelope.permission}
            </span>
          )}
        </div>
        <Markdown
          text={envelope.body}
          className="max-w-none"
          lineBreaks
        />
        <RawToggle raw={envelope.raw} defaultOpen={defaultRawOpen} />
      </div>
    </div>
  );
}

function statusSignal(event: string): {
  signal: "ok" | "failed" | "warn" | undefined;
  accent: string;
  badge: string;
} {
  switch (event) {
    case "turn_end":
      return {
        signal: "ok",
        accent: "border-l-ok text-ok",
        badge: "border-ok/40 bg-ok/10 text-ok",
      };
    case "error":
    case "exit":
      return {
        signal: "failed",
        accent: "border-l-danger text-danger",
        badge: "border-danger/40 bg-danger/10 text-danger",
      };
    case "waiting":
    case "loop_limit":
      return {
        signal: "warn",
        accent: "border-l-warn text-warn-fg",
        badge: "border-warn/40 bg-warn/10 text-warn-fg",
      };
    default:
      return {
        signal: undefined,
        accent: "border-l-border-strong text-muted",
        badge: "border-border bg-raised text-muted",
      };
  }
}

/** Trim leading `subject (subjectName)` prefix from headline when already shown in the header. */
function conciseStatusHeadline(receipt: StatusReceipt): string {
  let text = receipt.headline;
  if (receipt.subject && text.startsWith(receipt.subject)) {
    text = text.slice(receipt.subject.length).trimStart();
    if (receipt.subjectName && text.startsWith(`(${receipt.subjectName})`)) {
      text = text.slice(receipt.subjectName.length + 2).trimStart();
    }
  }
  return text || receipt.headline;
}

/** Compact status strip for `#743` `kind="status"` automatic receipts. */
export function StatusReceiptBar({
  receipt,
  timestamp,
  inBubble = false,
  defaultRawOpen = false,
}: {
  receipt: StatusReceipt;
  timestamp: string | null;
  inBubble?: boolean;
  defaultRawOpen?: boolean;
}) {
  const { t } = useTranslation();
  const senderLabel = structuredSenderLabel(receipt, t("external delivery"));
  const tone = statusSignal(receipt.event);
  const displayTime = timestamp ?? receipt.sent;
  const headline = conciseStatusHeadline(receipt);
  const Icon =
    receipt.event === "turn_end"
      ? CheckCircleIcon
      : receipt.event === "error" || receipt.event === "exit"
        ? WarningCircleIcon
        : ClockIcon;

  return (
    <div
      data-structured-message="status"
      data-status-event={receipt.event}
      data-signal={tone.signal}
      className={cn(
        inBubble ? "py-1" : "border-b border-border px-4 py-2 max-sm:px-3",
        "border-l-2 bg-raised/40",
        tone.accent.split(" ")[0],
      )}
    >
      <div className="flex flex-wrap items-center gap-x-2 gap-y-1 font-mono text-2xs leading-4">
        <Icon className={cn("size-3.5 shrink-0", tone.accent.split(" ")[1])} />
        <span data-label="" className="shrink-0 font-semibold text-fg">
          {senderLabel}
        </span>
        <span className={cn("shrink-0 border px-1.5 py-px text-[10px]", tone.badge)}>
          {receipt.event}
        </span>
        {(receipt.subjectName || receipt.subject) && (
          <span className="max-w-full min-w-0 break-all text-fg" title={receipt.subject ?? undefined}>
            {receipt.subjectName ?? receipt.subject}
            {receipt.subjectName && receipt.subject ? (
              <span className="ml-1 text-faint">({receipt.subject})</span>
            ) : null}
          </span>
        )}
        {displayTime && (
          <span className="ml-auto shrink-0 whitespace-nowrap tabular-nums text-[10px] text-faint">
            {formatTime(displayTime)}
          </span>
        )}
      </div>
      <div className="mt-1 flex flex-col gap-0.5 pl-5 font-mono text-[11px] leading-4 text-faint">
        <div className="break-words text-muted">{headline}</div>
        {receipt.detail && <div className="break-words text-muted">{receipt.detail}</div>}
        {receipt.lastMessage && (
          <div className="break-words" title={receipt.lastMessage}>
            {t("last message")}: {receipt.lastMessage}
          </div>
        )}
      </div>
      <div className="pl-5">
        <RawToggle raw={receipt.raw} defaultOpen={defaultRawOpen} compact />
      </div>
    </div>
  );
}

/** Dispatch any parsed structured user-role message to its card or status bar. */
export function StructuredMessageRow({
  message,
  item,
  inBubble = false,
  defaultRawOpen = false,
}: {
  message: StructuredUserMessage;
  item: TranscriptItem;
  inBubble?: boolean;
  defaultRawOpen?: boolean;
}) {
  switch (message.kind) {
    case "decision":
      return (
        <DecisionCard
          decision={message}
          timestamp={item.timestamp}
          inBubble={inBubble}
          defaultRawOpen={defaultRawOpen}
        />
      );
    case "status":
      return (
        <StatusReceiptBar
          receipt={message}
          timestamp={item.timestamp}
          inBubble={inBubble}
          defaultRawOpen={defaultRawOpen}
        />
      );
    case "cross_session":
      return (
        <CrossSessionCard
          envelope={message}
          timestamp={item.timestamp}
          inBubble={inBubble}
          defaultRawOpen={defaultRawOpen}
        />
      );
  }
}
