/*
 * The small pieces step 01's cards are built of: the status chip, a command
 * shown verbatim with its copy button, the method picker, the embedded
 * terminal of a running task, the last lines of a failed one, and the card
 * action primitives (the main button, the link-style button, the official
 * guide link, the action row and the quota bar).
 */
import { ArrowUpRightIcon, CheckIcon, CopyIcon, TerminalWindowIcon } from "@phosphor-icons/react";
import { type KeyboardEvent, type ReactNode, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { useInterval } from "usehooks-ts";
import { LiveDot } from "@/components/live-dot";
import { Button } from "@/components/ui/button";
import type { QuotaWindow } from "@/features/accounts/use-accounts";
import { XtermPane } from "@/features/terminals/lazy-xterm-pane";
import { useCopy } from "@/lib/clipboard";
import { cn } from "@/lib/cn";
import { formatResetAt } from "@/lib/format";
import { elapsed } from "./tools-model";

/** What a status chip says with its colour: only the state, never decoration. */
export type ChipTone = "ready" | "running" | "failed" | "warn" | "neutral";

export function StatusChip({ tone, children }: { tone: ChipTone; children: ReactNode }) {
  const signal = tone === "running" ? "live" : tone === "failed" ? "failed" : tone === "warn" ? "warn" : undefined;
  return (
    <span
      role="status"
      data-tone={tone}
      data-signal={signal}
      className={cn(
        "inline-flex h-4 shrink-0 items-center gap-1 rounded-sm px-1.5 font-mono text-[10px] font-medium whitespace-nowrap",
        tone === "ready" && "text-fg shadow-[inset_0_0_0_1px_var(--color-fg)]",
        tone === "running" && "text-ok shadow-[inset_0_0_0_1px_var(--color-ok)]",
        tone === "failed" && "text-danger shadow-[inset_0_0_0_1px_var(--color-danger)]",
        tone === "warn" && "text-warn-fg shadow-[inset_0_0_0_1px_var(--color-warn-fg)]",
        tone === "neutral" && "text-muted shadow-[inset_0_0_0_1px_var(--color-border-strong)]",
      )}
    >
      {tone === "ready" && <CheckIcon className="size-2.5" aria-hidden="true" />}
      {/* Blinks once a second; steady under reduced motion (LiveDot). */}
      {tone === "running" && <LiveDot className="size-1.5 bg-ok" />}
      {children}
    </span>
  );
}

/** A command, exactly as it will run, with a button that copies it. */
export function CommandWell({ command, testId }: { command: string; testId?: string }) {
  const { t } = useTranslation();
  const { copied, copy } = useCopy();
  return (
    <div data-testid={testId} className="flex min-h-9 items-center gap-2.5 rounded-sm border border-border bg-raised py-1.5 pr-1.5 pl-3 font-mono text-xs">
      <span aria-hidden="true" className="text-faint select-none">
        $
      </span>
      <code data-command="" className="min-w-0 flex-1 break-all text-fg">
        {command}
      </code>
      <button
        type="button"
        aria-label={t("Copy command")}
        title={copied ? t("Copied") : t("Copy command")}
        onClick={() => copy(command)}
        className="flex size-6 shrink-0 items-center justify-center rounded-sm text-muted hover:bg-hover hover:text-fg"
      >
        {copied ? <CheckIcon className="size-3.5" /> : <CopyIcon className="size-3.5" />}
      </button>
    </div>
  );
}

/** "Copy command" as a button of a card's action row. */
export function CopyCommandButton({ command, primary = false, disabled }: { command: string; primary?: boolean; disabled?: boolean }) {
  const { t } = useTranslation();
  const { copied, copy } = useCopy();
  return (
    <Button
      variant={primary ? "primary" : "secondary"}
      data-guide-primary={primary ? "" : undefined}
      disabled={disabled}
      onClick={() => copy(command)}
    >
      {copied && <CheckIcon className="size-3.5" aria-hidden="true" />}
      {copied ? t("Copied") : t("Copy command")}
    </Button>
  );
}

/** A row of radios drawn as one segmented control; the arrow keys move the choice. */
export function Segmented<T extends string>({ label, value, options, onChange }: { label: string; value: T; options: { value: T; label: ReactNode }[]; onChange: (value: T) => void }) {
  const group = useRef<HTMLDivElement>(null);
  const onKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    const step = event.key === "ArrowRight" || event.key === "ArrowDown" ? 1 : event.key === "ArrowLeft" || event.key === "ArrowUp" ? -1 : 0;
    if (!step) return;
    event.preventDefault();
    const at = options.findIndex((o) => o.value === value);
    const next = options[(at + step + options.length) % options.length]!;
    onChange(next.value);
    group.current?.querySelector<HTMLButtonElement>(`[data-value="${next.value}"]`)?.focus();
  };
  return (
    <div ref={group} role="radiogroup" aria-label={label} onKeyDown={onKeyDown} className="inline-flex rounded-sm border border-border-strong">
      {options.map((option) => {
        const on = option.value === value;
        return (
          <button
            key={option.value}
            type="button"
            role="radio"
            aria-checked={on}
            tabIndex={on ? 0 : -1}
            data-value={option.value}
            onClick={() => onChange(option.value)}
            className={cn(
              "h-6 border-l border-border-strong px-2.5 font-mono text-2xs whitespace-nowrap first:rounded-l-[calc(var(--radius-sm)-1px)] first:border-l-0 last:rounded-r-[calc(var(--radius-sm)-1px)]",
              on ? "bg-fg text-bg" : "text-muted hover:bg-hover hover:text-fg",
            )}
          >
            {option.label}
          </button>
        );
      })}
    </div>
  );
}

/** The running time of a task, ticking once a second. */
function Elapsed({ since }: { since: string }) {
  const [now, setNow] = useState(() => Date.now());
  useInterval(() => setNow(Date.now()), 1000);
  return <span className="font-mono text-2xs text-[#a4abb5] tabular-nums">{elapsed(since, now)}</span>;
}

/**
 * A running task's terminal, embedded (dark in both themes, like every
 * terminal here): its header with the time it has run and Stop, then the
 * shim-hosted terminal itself, which a reopened window attaches to again.
 * The focus never moves in by itself; a click or F6 takes it there.
 */
export function TaskTerminal({ terminalId, startedAt, onStop, stopLabel }: { terminalId: string; startedAt: string; onStop: (() => void) | null; stopLabel?: string }) {
  const { t } = useTranslation();
  return (
    <div role="region" aria-label={t("Terminal · on this device")} data-setup-terminal={terminalId} data-allow-color="" className="mt-2.5 overflow-hidden rounded-md border border-[#2b313a] bg-[#0f1115]">
      <div className="flex h-8 items-center gap-2 border-b border-[#2b313a] pr-1.5 pl-2.5 font-mono text-2xs text-[#a4abb5]">
        <TerminalWindowIcon className="size-3" aria-hidden="true" />
        <span className="min-w-0 flex-1 truncate">{t("Terminal · on this device")}</span>
        <Elapsed since={startedAt} />
        {onStop && (
          <button type="button" data-testid="task-stop" onClick={onStop} className="h-5 rounded-sm border border-[#5c6470] px-2 text-[#e9ebee] hover:bg-[#1e222a]">
            {stopLabel ?? t("Stop")}
          </button>
        )}
      </div>
      <div className="h-[220px] max-[960px]:h-[160px]">
        <XtermPane id={terminalId} visible />
      </div>
    </div>
  );
}

/** The last lines a failed task printed (the server keeps them, redacted). */
export function TailBlock({ lines }: { lines: string[] }) {
  const { t } = useTranslation();
  if (lines.length === 0) return null;
  return (
    <pre
      aria-label={t("Terminal · on this device")}
      data-testid="task-tail"
      className="mt-2.5 max-h-40 overflow-auto rounded-sm border border-border bg-raised px-2.5 py-2 font-mono text-2xs leading-4 whitespace-pre-wrap text-fg"
    >
      {lines.join("\n")}
    </pre>
  );
}

/** A quota bar: how much of the window is gone, and when it starts over. */
export function QuotaBar({ label, window }: { label: string; window: QuotaWindow }) {
  const { t } = useTranslation();
  const used = Math.max(0, Math.min(100, Math.round(window.usedPercent)));
  const resets = formatResetAt(window.resetsAt);
  return (
    <div data-quota={label} className="min-w-0">
      <div className="font-mono text-2xs leading-4 text-muted">{t(label)}</div>
      <div className="mt-1 flex items-center gap-2">
        <span className="h-1 w-14 shrink-0 overflow-hidden bg-border">
          <span
            data-signal={used >= 90 ? "failed" : used >= 80 ? "warn" : undefined}
            className={cn("block h-full", used >= 90 ? "bg-danger" : used >= 80 ? "bg-warn" : "bg-fg")}
            style={{ width: `${used}%` }}
          />
        </span>
        <span className="font-mono text-2xs whitespace-nowrap tabular-nums">{t("{{n}}% used", { n: used })}</span>
      </div>
      {resets && <div className="mt-0.5 font-mono text-[10px] leading-3.5 text-faint">{t("resets {{t}}", { t: resets })}</div>}
    </div>
  );
}

/** A text button that reads as a link (the secondary ways of a card). */
export function LinkButton({ children, onClick, disabled, testId }: { children: ReactNode; onClick: () => void; disabled?: boolean; testId?: string }) {
  return (
    <button
      type="button"
      data-testid={testId}
      disabled={disabled}
      onClick={onClick}
      className="inline-flex h-7 items-center text-xs text-fg underline decoration-border-strong underline-offset-[3px] hover:decoration-fg disabled:pointer-events-none disabled:opacity-40"
    >
      {children}
    </button>
  );
}

/** An official page, opened outside the app. */
export function DocsLink({ href, label, primary = false, className }: { href: string; label: string; primary?: boolean; className?: string }) {
  return (
    <a
      href={href}
      target="_blank"
      rel="noopener noreferrer"
      data-variant={primary ? "primary" : undefined}
      data-guide-primary={primary ? "" : undefined}
      className={cn(
        primary
          ? "inline-flex h-7 items-center gap-1 rounded-sm border border-fg bg-fg px-3 text-xs font-medium text-bg hover:bg-fg/85"
          : "inline-flex h-7 items-center gap-0.5 text-xs text-fg underline decoration-border-strong underline-offset-[3px] hover:decoration-fg",
        className,
      )}
    >
      {label}
      <ArrowUpRightIcon className="size-3" aria-hidden="true" />
    </a>
  );
}

/** The card's main button: the page's primary when this card holds it. */
export function MainButton({ primary, children, onClick, disabled, testId }: { primary: boolean; children: ReactNode; onClick: () => void; disabled?: boolean; testId?: string }) {
  return (
    <Button variant={primary ? "primary" : "secondary"} data-guide-primary={primary ? "" : undefined} data-testid={testId} disabled={disabled} onClick={onClick}>
      {children}
    </Button>
  );
}

export function Actions({ children, className }: { children: ReactNode; className?: string }) {
  return <div className={cn("mt-3 flex flex-wrap items-center gap-x-2.5 gap-y-2", className)}>{children}</div>;
}

/** Why a button is grey (this page not the app's). */
export function Blocked({ online, canInstall }: { online: boolean; canInstall: boolean }) {
  const { t } = useTranslation();
  if (!canInstall) return <p className="mt-2 text-2xs leading-4 text-muted">{t("These run from the Droppen app on this device. Copy the command and run it in your own Terminal.")}</p>;
  if (!online) return <p data-signal="failed" className="mt-2 text-2xs leading-4 text-danger">{t("Offline. Installing, signing in and Droppen need the internet; everything else works.")}</p>;
  return null;
}
