/*
 * One tool call in the transcript, with what it changed or printed.
 */
import {
  ArrowBendDownRightIcon,
  CaretRightIcon,
  CheckIcon,
  CopyIcon,
  FilePlusIcon,
  FileTextIcon,
  GlobeIcon,
  ListChecksIcon,
  MagnifyingGlassIcon,
  PaperPlaneTiltIcon,
  PencilSimpleIcon,
  PlugsIcon,
  ProhibitIcon,
  QuestionIcon,
  RobotIcon,
  TerminalIcon,
  WrenchIcon,
  XCircleIcon,
} from "@phosphor-icons/react";
import { memo, useContext, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { LightboxImage } from "@/components/image-lightbox";
import { LiveDot } from "@/components/live-dot";
import { useTicker } from "@/lib/ticker";
import { useLazyFold } from "@/features/sessions/lazy-fold";
import { asyncLaunchAckOf } from "@/features/sessions/session-activity";
import {
  classifyToolStatus,
  formatToolDuration,
  splitToolName,
  toolCategoryOf,
  toolDurationMs,
  toolSummaryOf,
  type ToolCategory,
} from "@/features/sessions/tool-meta";
import {
  InBubbleContext,
  InRaisedSurfaceContext,
  InStepGroupContext,
  StepNumberContext,
  type TranscriptItem,
} from "@/features/sessions/transcript-context";
import { useCopy } from "@/lib/clipboard";
import { cn } from "@/lib/cn";
import { cachedDiffFor, DIFF_MAX_ROWS, type DiffRow } from "@/lib/diff";
import { formatExactTime } from "@/lib/format";
import type { IconComponent } from "@/lib/icon";

const COLLAPSE_LINE_LIMIT = 20;
const COLLAPSE_CHAR_LIMIT = 1600;
const PREVIEW_LINES = 14;
const PREVIEW_CHARS = 1200;
/**
 * Collapsed long-output preview clamps cleanly to an exact integer multiple of
 * `leading-4.5` (1.125rem) so narrow viewports never slice the bottom line in
 * half, with a soft bottom fade hinting that more output follows.
 */
const COLLAPSED_PREVIEW_STYLE = {
  maxHeight: `calc(${PREVIEW_LINES} * 1.125rem)`,
  maskImage: "linear-gradient(to bottom, #000 calc(100% - 1.5rem), transparent)",
  WebkitMaskImage: "linear-gradient(to bottom, #000 calc(100% - 1.5rem), transparent)",
} as const;

const CATEGORY_ICON: Record<ToolCategory, IconComponent> = {
  shell: TerminalIcon,
  read: FileTextIcon,
  edit: PencilSimpleIcon,
  write: FilePlusIcon,
  search: MagnifyingGlassIcon,
  web: GlobeIcon,
  message: PaperPlaneTiltIcon,
  agent: RobotIcon,
  checklist: ListChecksIcon,
  question: QuestionIcon,
  mcp: PlugsIcon,
  other: WrenchIcon,
};

function detailLineClass(line: string): string | undefined {
  if (line.startsWith("+")) return "text-ok";
  if (line.startsWith("-")) return "text-danger";
  if (line.startsWith("***") || line.startsWith("@@")) return "text-faint";
  return undefined;
}

export function DetailPre({ item }: { item: TranscriptItem }) {
  const { t } = useTranslation();
  const inRaisedSurface = useContext(InRaisedSurfaceContext);
  const asDiff =
    item.kind === "tool_use" &&
    (item.toolName === "Edit" || item.toolName === "edit" || item.toolName === "apply_patch");
  return (
    <pre
      data-diff={asDiff ? "" : undefined}
      data-step-well=""
      className={cn(
        "mt-1 mb-1.5 max-h-96 overflow-auto rounded-sm px-2.5 py-1.5 font-mono text-2xs leading-4.5 whitespace-pre-wrap break-words text-fg/85",
        inRaisedSurface ? "bg-bg" : "bg-raised",
      )}
    >
      {asDiff
        ? item.detail!.split("\n").map((line, i) => (
            <span key={i} className={detailLineClass(line)}>
              {line}
              {"\n"}
            </span>
          ))
        : item.detail}
      {item.truncated && <span data-signal="truncated" className="text-warn-fg"> {t("…[truncated]")}</span>}
    </pre>
  );
}

function countLines(text: string): number {
  let count = 1;
  for (let i = text.indexOf("\n"); i >= 0; i = text.indexOf("\n", i + 1)) count++;
  return count;
}

function CopyButton({ text }: { text: string | (() => string) }) {
  const { t } = useTranslation();
  const { copied, copy } = useCopy();
  const label = copied ? t("copied") : t("copy");
  return (
    <button
      type="button"
      onClick={() => copy(typeof text === "function" ? text() : text)}
      aria-label={label}
      title={label}
      className="inline-flex h-6 shrink-0 cursor-pointer items-center gap-1 rounded-sm bg-transparent px-2 font-mono text-2xs text-faint hover:bg-hover hover:text-fg"
    >
      {copied ? (
        <CheckIcon aria-hidden="true" className="size-3 shrink-0" />
      ) : (
        <CopyIcon aria-hidden="true" className="size-3 shrink-0" />
      )}
      <span>{label}</span>
    </button>
  );
}

function SectionHeader({
  title,
  signal,
  meta,
  lineCount,
  stats,
  copyText,
}: {
  title: string;
  signal?: "failed" | "rejected";
  meta?: string | null;
  lineCount?: number;
  stats?: { adds: number; dels: number } | null;
  copyText?: string | (() => string) | null;
}) {
  const { t } = useTranslation();
  return (
    <div className="flex min-w-0 items-center justify-between gap-2 pb-1 font-mono text-2xs text-muted">
      <div className="flex min-w-0 items-center gap-2">
        <span
          data-signal={signal}
          className={cn(
            "shrink-0",
            signal === "failed"
              ? "text-danger"
              : signal === "rejected"
                ? "text-warn-fg"
                : "text-muted",
          )}
        >
          {title}
        </span>
        {stats && (stats.adds > 0 || stats.dels > 0) && (
          <span data-diff="" className="inline-flex shrink-0 items-center gap-1 tabular-nums">
            {stats.adds > 0 && <span className="text-ok">+{stats.adds}</span>}
            {stats.dels > 0 && <span className="text-danger">−{stats.dels}</span>}
          </span>
        )}
        {meta && (
          <span className="min-w-0 truncate text-faint" title={meta}>
            {meta}
          </span>
        )}
        {lineCount !== undefined && lineCount > 1 && (
          <span className="shrink-0 tabular-nums text-faint">{t("{{n}} lines", { n: lineCount })}</span>
        )}
      </div>
      {copyText ? <CopyButton text={copyText} /> : null}
    </div>
  );
}

function CollapsiblePre({
  text,
  asDiff = false,
  truncated = false,
  error = false,
  expanded: controlledExpanded,
  onExpandedChange,
  surfaceClass,
}: {
  text: string;
  asDiff?: boolean;
  truncated?: boolean;
  error?: boolean;
  expanded?: boolean;
  onExpandedChange?: (next: boolean) => void;
  surfaceClass: string;
}) {
  const { t } = useTranslation();
  const [localExpanded, setLocalExpanded] = useState(false);
  const expanded = controlledExpanded ?? localExpanded;
  const toggleExpanded = () => {
    const next = !expanded;
    if (onExpandedChange) onExpandedChange(next);
    else setLocalExpanded(next);
  };
  const { lineCount, isLong, previewText } = useMemo(() => {
    const lines = text.split("\n");
    const long = lines.length > COLLAPSE_LINE_LIMIT || text.length > COLLAPSE_CHAR_LIMIT;
    let preview = text;
    if (long) {
      const lineClamped =
        lines.length > PREVIEW_LINES ? lines.slice(0, PREVIEW_LINES).join("\n") : text;
      preview =
        lineClamped.length > PREVIEW_CHARS
          ? `${lineClamped.slice(0, PREVIEW_CHARS)}…`
          : lineClamped;
    }
    return { lineCount: lines.length, isLong: long, previewText: preview };
  }, [text]);
  const collapsedPreview = isLong && !expanded;
  const shownText = collapsedPreview ? previewText : text;
  const shownDiffLines = useMemo(() => (asDiff ? shownText.split("\n") : null), [asDiff, shownText]);
  const expandLabel =
    lineCount > PREVIEW_LINES
      ? t("Show all {{n}} lines", { n: lineCount })
      : t("Show full output");

  return (
    <div>
      <div data-step-well="" className={cn("rounded-sm px-2.5 py-2", surfaceClass)}>
        <pre
          data-diff={asDiff ? "" : undefined}
          data-signal={error && !asDiff ? "failed" : undefined}
          data-collapsed-preview={collapsedPreview ? "" : undefined}
          style={collapsedPreview ? COLLAPSED_PREVIEW_STYLE : undefined}
          className={cn(
            "font-mono text-2xs leading-4.5 whitespace-pre-wrap break-words",
            collapsedPreview ? "overflow-hidden" : "max-h-96 overflow-auto",
            error && !asDiff ? "text-danger" : "text-fg/85",
          )}
        >
          {shownDiffLines
            ? shownDiffLines.map((line, i) => (
                <span key={i} className={detailLineClass(line)}>
                  {line}
                  {"\n"}
                </span>
              ))
            : shownText}
          {truncated && !collapsedPreview && (
            <span data-signal="truncated" className="text-warn-fg"> {t("…[truncated]")}</span>
          )}
        </pre>
      </div>
      {isLong && (
        <button
          type="button"
          data-expand-output=""
          onClick={toggleExpanded}
          className="mt-1 flex h-6 w-full cursor-pointer items-center rounded-sm px-2.5 text-left font-mono text-2xs text-muted hover:bg-hover hover:text-fg"
        >
          {expanded ? t("Collapse") : expandLabel}
        </button>
      )}
    </div>
  );
}

/** The rows of a diff card: real line numbers when the CLI recorded hunks. */
function DiffRows({ rows, surfaceClass }: { rows: DiffRow[]; surfaceClass: string }) {
  const { t } = useTranslation();
  const shown = rows.slice(0, DIFF_MAX_ROWS);
  const hidden = rows.length - shown.length;
  // A recomputed diff has no file line numbers to show, so the gutter goes.
  const hasLineNumbers = shown.some((r) => r.oldLn !== undefined || r.newLn !== undefined);
  return (
    <div data-diff="" data-step-well="" className={cn("max-h-96 overflow-auto rounded-sm py-1 font-mono text-2xs leading-4.5", surfaceClass)}>
      {shown.map((row, i) => (
        <div
          key={i}
          className={cn(
            "flex",
            row.type === "add" && "bg-ok/9 text-ok",
            row.type === "del" && "bg-danger/8 text-danger",
            row.type === "hunk" && "text-faint",
            row.type === "ctx" && "text-fg/85",
          )}
        >
          {hasLineNumbers && (
            <span data-diff-gutter="" className="w-9 shrink-0 border-r border-border pr-2 text-right tabular-nums opacity-80 select-none">
              {row.newLn ?? row.oldLn ?? ""}
            </span>
          )}
          <span className="w-5 shrink-0 text-center select-none">
            {row.type === "add" ? "+" : row.type === "del" ? "−" : " "}
          </span>
          <span className="min-w-0 pr-2 break-all whitespace-pre-wrap">{row.text}</span>
        </div>
      ))}
      {hidden > 0 && (
        <div className="px-2 py-0.5 text-faint">{hidden === 1 ? t("…1 more line") : t("…{{n}} more lines", { n: hidden })}</div>
      )}
    </div>
  );
}

function diffRowsAsText(rows: DiffRow[]): string {
  return rows
    .map((row) =>
      row.type === "add"
        ? `+ ${row.text}`
        : row.type === "del"
          ? `- ${row.text}`
          : row.type === "hunk"
            ? "@@"
            : `  ${row.text}`,
    )
    .join("\n");
}

/** Thumbnails for images a result carried, rather than the literal `[1 image]`. */
function ResultImages({ paths }: { paths: string[] }) {
  return (
    <div className="flex flex-wrap items-start gap-1.5 px-2.5 py-2">
      {paths.map((p) => (
        <LightboxImage
          key={p}
          source={{ kind: "host", path: p }}
          alt={p}
          frameClassName="max-w-[min(15rem,100%)]"
          thumbClassName="max-h-40 rounded-sm border border-border object-contain"
        />
      ))}
    </div>
  );
}

/**
 * Live elapsed wall time for an actively running tool call, driven by the
 * shared 1 Hz `useTicker` clock (auto-paused when the pane or tab is hidden).
 *
 * `startedAt` is stamped by the device's clock while `now` comes from the
 * browser's clock (see `turn-status.tsx`), so skew or backwards clock steps can
 * make `now - startMs` negative or smaller than a previous reading. Starting
 * the high-water latch at `0` and latching the highest elapsed duration seen
 * for the same start time guarantees the readout is always `>= 0` and never
 * jumps backwards.
 */
function LiveToolDuration({ startedAt }: { startedAt: string | null | undefined }) {
  const startMs = startedAt ? Date.parse(startedAt) : Number.NaN;
  const validStart = !Number.isNaN(startMs);
  const now = useTicker(1000, validStart);
  const highWaterRef = useRef<{ startMs: number; ms: number }>({ startMs: Number.NaN, ms: 0 });
  if (!validStart) return null;
  if (highWaterRef.current.startMs !== startMs) {
    highWaterRef.current = { startMs, ms: 0 };
  }
  const elapsedMs = Math.max(highWaterRef.current.ms, now - startMs);
  highWaterRef.current.ms = elapsedMs;
  const formatted = formatToolDuration(elapsedMs);
  if (!formatted) return null;
  return (
    <span data-live-duration="" className="shrink-0 tabular-nums text-faint">
      {formatted}
    </span>
  );
}

/**
 * One tool call, with the result it produced folded into the same card when
 * that result is inside the loaded window. Edits render as a diff instead of
 * the raw old/new blob, and their success output — "the file has been
 * updated" — is dropped, because the diff above it already said so.
 *
 * Memoized on its own props. The pairing map and running-call set live in
 * context and are read once in [`ItemBlock`], which hands this row only the one
 * result that answers it and whether this call is currently running.
 */
export const ToolLine = memo(function ToolLine({
  item,
  result,
  live = false,
  permissionRejected = false,
  defaultOpen = false,
}: {
  item: TranscriptItem;
  result?: TranscriptItem;
  /** Whether this call is currently in flight in the active turn. */
  live?: boolean;
  /** Structured permission record confirms this call was rejected or cancelled. */
  permissionRejected?: boolean;
  /** Initial disclosure state (collapsed by default so body DOM mounts lazily). */
  defaultOpen?: boolean;
}) {
  const { t } = useTranslation();
  const inBubble = useContext(InBubbleContext);
  const inStepGroup = useContext(InStepGroupContext);
  const inRaisedSurface = useContext(InRaisedSurfaceContext);
  const onRaisedSurface = inStepGroup || inRaisedSurface;
  const fold = useLazyFold(defaultOpen);
  // Preserve "Show all N lines" across collapsing/re-opening this card.
  const [inputExpanded, setInputExpanded] = useState(false);
  const [outputExpanded, setOutputExpanded] = useState(false);
  const isUse = item.kind === "tool_use";
  // Inside a folded run the steps are a real sequence, so they carry numbers
  // and inherit horizontal alignment from the step-group guide rather than
  // adding a second `px-4`.
  const stepNo = useContext(StepNumberContext);
  const rowClass = inStepGroup ? undefined : inBubble ? "py-0.5" : "px-4 py-0.5";

  const ack = result ? asyncLaunchAckOf(result) : null;
  const status = classifyToolStatus(item, result, Boolean(live), ack, permissionRejected);
  const isFailed = status.kind === "failed";
  const isRejected = status.kind === "rejected";

  const { rows, stats } = isUse
    ? cachedDiffFor(item, result?.structuredPatch)
    : { rows: null, stats: null };
  // A diff is its own report; everything else still wants its output shown.
  const showResultBody = result !== undefined && (rows === null || result.isError);
  const resultText = ack
    ? ack === "agent"
      ? t("async agent started")
      : t("running in the background")
    : result?.text;
  const resultBody = showResultBody ? result.detail || resultText || null : null;

  const durationMs = toolDurationMs(item, result);
  const duration = formatToolDuration(durationMs);

  const category = isUse ? toolCategoryOf(item.toolName) : "other";
  const CategoryIcon = isUse ? CATEGORY_ICON[category] : ArrowBendDownRightIcon;
  const split = isUse ? splitToolName(item.toolName) : { server: null, tool: "" };
  const summary = toolSummaryOf(item);
  const commandOnly = isUse && item.text.trimStart().startsWith("$ ");
  const callDetail = item.detail ?? (commandOnly ? item.text : item.meta?.startsWith("$ ") ? item.meta : null);
  const inputMeta = item.meta && !item.meta.startsWith("$ ") ? item.meta : null;

  const resultImages = result?.images ?? null;
  const hasInputSection = rows === null && (!!callDetail || !!inputMeta);
  const hasOutputSection = !!resultBody || !!result?.meta;
  const hasBody =
    rows !== null ||
    hasInputSection ||
    hasOutputSection ||
    (resultImages !== null && resultImages.length > 0);

  // Flat mode draws no per-turn header, so hover answers "when was this" and
  // how long it took.
  const exact = [
    formatExactTime(item.timestamp),
    duration && `${t("how long the call took")}: ${duration}`,
  ]
    .filter(Boolean)
    .join(" · ") || undefined;

  const iconSignal = isFailed ? "failed" : isRejected ? "rejected" : undefined;
  const rowContent = (
    <span className="flex min-w-0 flex-nowrap items-center gap-1.5 font-mono text-2xs leading-4">
      {hasBody ? (
        <CaretRightIcon
          data-row-caret=""
          aria-hidden="true"
          className="size-3 shrink-0 text-faint group-open/tool:rotate-90"
        />
      ) : stepNo !== null ? (
        <span data-row-caret="" aria-hidden="true" className="w-3 shrink-0" />
      ) : null}
      {stepNo !== null && (
        <span aria-hidden="true" className="w-4 shrink-0 tabular-nums text-faint">
          {String(stepNo).padStart(2, "0")}
        </span>
      )}
      <span
        data-signal={iconSignal}
        title={item.toolName ?? undefined}
        role={isUse ? "img" : undefined}
        aria-label={isUse ? item.toolName ?? t("tool") : undefined}
        className={cn(
          "inline-flex shrink-0 items-center",
          isFailed ? "text-danger" : isRejected ? "text-warn-fg" : isUse ? "text-muted" : "text-faint",
        )}
      >
        <CategoryIcon aria-hidden="true" className="size-3.5 shrink-0" />
      </span>
      {isUse && (
        <span
          data-tool-name=""
          data-signal={isFailed ? "failed" : undefined}
          title={item.toolName ?? undefined}
          className={cn(
            "min-w-0 max-w-[9.5rem] shrink truncate sm:max-w-[13rem]",
            isFailed ? "text-danger" : "text-fg",
          )}
        >
          {split.server ? (
            <>
              <span className={isFailed ? "text-danger/80" : "text-faint"}>{split.server}:</span>
              <span>{split.tool}</span>
            </>
          ) : (
            <span>{split.tool || t("tool")}</span>
          )}
        </span>
      )}
      {summary.text || summary.hint ? (
        <span
          data-signal={isFailed ? "failed" : undefined}
          className="flex min-w-0 flex-1 items-baseline gap-1.5 overflow-hidden"
          title={summary.title}
        >
          {summary.text ? (
            <>
              <span
                className={cn(
                  "min-w-0 flex-1",
                  isUse ? "truncate" : "line-clamp-2 break-words",
                  isFailed ? "text-danger" : isUse ? "text-muted" : "text-faint",
                )}
              >
                {summary.text}
              </span>
              {summary.hint && (
                <span className="hidden max-w-[35%] shrink-0 truncate text-faint sm:inline">
                  {summary.hint}
                </span>
              )}
            </>
          ) : (
            <span className="min-w-0 flex-1 truncate text-faint">{summary.hint}</span>
          )}
        </span>
      ) : null}
      <span className="ml-auto flex shrink-0 flex-nowrap items-center gap-1.5 whitespace-nowrap tabular-nums">
        {stats && (stats.adds > 0 || stats.dels > 0) && (
          <span data-diff="" className="inline-flex shrink-0 items-center gap-1 tabular-nums">
            {stats.adds > 0 && <span className="text-ok">+{stats.adds}</span>}
            {stats.dels > 0 && <span className="text-danger">−{stats.dels}</span>}
          </span>
        )}
        {duration ? (
          <span className="shrink-0 tabular-nums text-faint">{duration}</span>
        ) : (
          status.kind === "running" && <LiveToolDuration startedAt={item.timestamp} />
        )}
        {status.kind === "running" && (
          <>
            <LiveDot title={t("still running")} className="bg-ok" />
            <span className="sr-only">{t("still running")}</span>
          </>
        )}
        {status.kind === "rejected" && (
          <span
            data-signal="rejected"
            className="inline-flex shrink-0 items-center gap-1 text-warn-fg"
            title={resultText ?? undefined}
          >
            <ProhibitIcon aria-hidden="true" className="size-3 shrink-0" />
            <span>{t("rejected")}</span>
          </span>
        )}
        {status.kind === "failed" && (
          <span
            data-signal="failed"
            className="inline-flex shrink-0 items-center gap-1 text-danger"
            title={resultText ?? undefined}
          >
            <XCircleIcon aria-hidden="true" className="size-3 shrink-0" />
            <span>
              {status.exitCode !== undefined ? (
                <>
                  <span className="hidden sm:inline @max-[28rem]/session-pane:hidden">{t("failed")} · </span>
                  <span>exit {status.exitCode}</span>
                </>
              ) : (
                t("failed")
              )}
            </span>
          </span>
        )}
        {status.kind === "background" && (
          <span className="shrink-0 text-faint" title={resultText ?? undefined}>
            {t("background")}
          </span>
        )}
        {status.kind === "succeeded" && (
          <span
            className="inline-flex shrink-0 items-center text-faint"
            title={status.exitCode !== undefined ? `exit ${status.exitCode}` : t("succeeded")}
            aria-label={t("succeeded")}
          >
            <CheckIcon aria-hidden="true" className="size-3 shrink-0" />
          </span>
        )}
      </span>
    </span>
  );

  const lineSurfaceClass = inStepGroup
    ? inBubble
      ? "-ml-[23px] block list-none rounded-sm py-1 pr-2 pl-[24px] [&::-webkit-details-marker]:hidden"
      : "-ml-[27px] block list-none rounded-sm py-1 pr-2.5 pl-[28px] [&::-webkit-details-marker]:hidden"
    : inBubble
      ? "block list-none rounded-sm px-2 py-1 [&::-webkit-details-marker]:hidden"
      : "block list-none rounded-sm px-3 py-1 [&::-webkit-details-marker]:hidden";
  const runningHighlight =
    status.kind === "running" ? (onRaisedSurface ? "bg-hover" : "bg-raised") : false;
  const detailSurface = onRaisedSurface ? "bg-bg" : "bg-raised";

  if (!hasBody) {
    return (
      <div data-step-row="tool" className={rowClass} title={exact}>
        <div className={cn(lineSurfaceClass, runningHighlight)}>{rowContent}</div>
      </div>
    );
  }

  const isRawDiff =
    isUse && (item.toolName === "Edit" || item.toolName === "edit" || item.toolName === "apply_patch");

  return (
    <details
      ref={fold.ref}
      open={fold.open}
      onToggle={fold.onToggle}
      data-step-row="tool"
      className={cn("group/tool", rowClass)}
    >
      <summary
        title={exact}
        className={cn(lineSurfaceClass, "cursor-pointer [&:hover]:bg-hover", runningHighlight)}
      >
        {rowContent}
      </summary>
      {fold.open && (
        <div
          data-step-detail=""
          className={cn(
            "mt-1 mb-2 space-y-2.5",
            inStepGroup ? "ml-px mr-1.5" : inBubble ? "ml-[26px]" : "ml-[30px]",
          )}
        >
          {rows !== null && (
            <div>
              <SectionHeader
                title={t("Diff")}
                meta={inputMeta}
                stats={stats}
                copyText={item.detail ?? (() => diffRowsAsText(rows))}
              />
              <DiffRows rows={rows} surfaceClass={detailSurface} />
            </div>
          )}
          {hasInputSection && (
            <div>
              <SectionHeader
                title={t("Input")}
                meta={inputMeta}
                lineCount={callDetail ? countLines(callDetail) : undefined}
                copyText={callDetail}
              />
              {callDetail && (
                <CollapsiblePre
                  text={callDetail}
                  asDiff={isRawDiff}
                  truncated={item.truncated}
                  expanded={inputExpanded}
                  onExpandedChange={setInputExpanded}
                  surfaceClass={detailSurface}
                />
              )}
            </div>
          )}
          {resultImages && resultImages.length > 0 && <ResultImages paths={resultImages} />}
          {hasOutputSection && (
            <div>
              <SectionHeader
                title={
                  isRejected
                    ? t("Rejected")
                    : isFailed
                      ? rows !== null
                        ? t("the edit failed")
                        : t("Error")
                      : t("Output")
                }
                signal={isFailed ? "failed" : isRejected ? "rejected" : undefined}
                meta={result?.meta}
                lineCount={resultBody ? countLines(resultBody) : undefined}
                copyText={resultBody}
              />
              {resultBody && (
                <CollapsiblePre
                  text={resultBody}
                  truncated={result?.truncated}
                  error={isFailed}
                  expanded={outputExpanded}
                  onExpandedChange={setOutputExpanded}
                  surfaceClass={detailSurface}
                />
              )}
            </div>
          )}
        </div>
      )}
    </details>
  );
});
