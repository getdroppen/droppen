/*
 * Shared display primitives for pending schedule approval rows and the
 * confirmation dialog: untrusted plain-text rendering with visible invisible
 * character badges, clickable `askedBy` session links, and danger-coloured
 * permission indicators.
 */
import { useTranslation } from "react-i18next";
import { useFeedSessions } from "@/app/global-feed";
import { MachineLink } from "@/app/machine-route";
import { shortSessionRef } from "@/features/sessions/cross-session";
import { cn } from "@/lib/cn";
import {
  classifyPermission,
  parseScheduleSessionRef,
  tokenizeUntrustedText,
  type StartSessionSchedule,
} from "./approval-model";

/**
 * Plain-text renderer for session-supplied values:
 * - No Markdown, HTML, or auto-linking.
 * - Wrapped in `<bdi>` for BiDi isolation.
 * - Preserves consecutive spaces (`whitespace-pre-wrap` or `whitespace-pre` for
 *   single-line truncated slots) so padding cannot hide suffixes.
 * - Invisible, zero-width, BiDi, variation-selector, control, and non-ASCII
 *   space characters render as explicit `U+XXXX` tokens.
 */
export function UntrustedText({
  text,
  multiline = false,
  preserveSingleLine = false,
  className,
}: {
  text: string;
  multiline?: boolean;
  preserveSingleLine?: boolean;
  className?: string;
}) {
  const segments = tokenizeUntrustedText(text, { multiline });
  return (
    <bdi
      dir="auto"
      className={cn(preserveSingleLine ? "whitespace-pre" : "whitespace-pre-wrap", className)}
    >
      {segments.map((segment, index) =>
        segment.kind === "text" ? (
          <span key={index}>{segment.value}</span>
        ) : (
          <span
            key={index}
            data-invisible-char={segment.code}
            className="mx-0.5 inline-block rounded-xs border border-border-strong bg-raised px-1 font-mono text-2xs font-medium text-warn-fg align-baseline select-all"
          >
            {segment.code}
          </span>
        ),
      )}
    </bdi>
  );
}

/** Clickable `<source>/<id>` session link for `askedBy`, or plain `<UntrustedText>` otherwise. */
export function AskedByRef({ askedBy, wrap = false }: { askedBy: string; wrap?: boolean }) {
  const sessions = useFeedSessions();
  const target = parseScheduleSessionRef(askedBy);
  if (!target) {
    return (
      <UntrustedText
        text={askedBy}
        preserveSingleLine={!wrap}
        className={wrap ? "break-words [overflow-wrap:anywhere]" : undefined}
      />
    );
  }
  const matched = sessions?.find((s) => s.source === target.source && s.id === target.id);
  const label = matched?.title?.trim() || shortSessionRef(askedBy);
  return (
    <MachineLink
      to="/sessions/$source/$id"
      params={{ source: target.source, id: target.id }}
      onClick={(e) => e.stopPropagation()}
      title={askedBy}
      className={cn(
        "underline decoration-border-strong underline-offset-2 hover:text-fg",
        wrap && "break-words [overflow-wrap:anywhere]",
      )}
    >
      <UntrustedText text={label} preserveSingleLine={!wrap} />
    </MachineLink>
  );
}

/**
 * Permission mode indicator for a waiting schedule.
 *
 * Waiting schedules never render as plain neutral text: dangerous and unknown
 * permissions use danger colour (unknown modes explicitly say so), and even a
 * mode this version considers safe is still marked with warning colour because
 * the server held the schedule for approval.
 */
export function PermissionDisplay({
  schedule,
  compact = false,
}: {
  schedule: StartSessionSchedule;
  compact?: boolean;
}) {
  const { t } = useTranslation();
  const kind = classifyPermission(schedule.action.source, schedule.action.permission, schedule.legacyStart);
  const raw = schedule.action.permission?.trim() ?? "";

  if (kind === "dangerous") {
    return (
      <span data-signal="failed" data-permission-kind="dangerous" className="font-mono font-medium text-danger">
        <UntrustedText text={raw} />
      </span>
    );
  }
  if (kind === "unknown") {
    return (
      <span
        data-signal="failed"
        data-permission-kind="unknown"
        className="inline-flex flex-wrap items-center gap-1 font-mono font-medium text-danger"
      >
        <UntrustedText text={raw} />
        <span className="font-sans text-2xs font-normal text-danger">
          {compact ? `(${t("unknown permission")})` : `— ${t("unknown permission")}`}
        </span>
      </span>
    );
  }
  if (kind === "cli_default") {
    return (
      <span data-signal="failed" data-permission-kind="cli_default" className="font-medium text-danger">
        {t("CLI default (depends on CLI settings)")}
      </span>
    );
  }
  return (
    <span data-signal="warn" data-permission-kind="safe" className="font-mono font-medium text-warn-fg">
      {raw ? <UntrustedText text={raw} /> : t("safe default")}
    </span>
  );
}
