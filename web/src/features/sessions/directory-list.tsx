/*
 * Where a session starts: the directories this device's sessions ran in, one
 * of them picked, any other typed or browsed to, and the chip that names the
 * pick in the composer's tray.
 */
import { CaretDownIcon, FolderIcon } from "@phosphor-icons/react";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { CapsLabel } from "@/components/ui/caps-label";
import { Input } from "@/components/ui/input";
import { cn } from "@/lib/cn";
import { basename, formatRelative } from "@/lib/format";
import { TRAY_CHIP_CLASS } from "./composer-tray";
import { DirBrowser } from "./dir-browser";
import { directoryLabel, type RecentDirectory } from "./new-session";
import { IS_MAC } from "./new-session-open";

/** A radio dot, drawn: the row is the control (as an answer's option is, `question-card.tsx`). */
function RadioMark({ on }: { on: boolean }) {
  return (
    <span
      aria-hidden="true"
      data-shape="radio"
      className={cn("flex size-3 shrink-0 items-center justify-center rounded-full border", on ? "border-fg text-fg" : "border-border-strong")}
    >
      {on && <span data-shape="dot" className="size-1.5 rounded-full bg-current" />}
    </span>
  );
}

/**
 * The body before anything is sent: the directories this device's sessions
 * ran in, one line each, the pick marked as a radio group marks it; then
 * 「显示全部（N）」 and a way to any other directory.
 */
export function DirectoryList({
  listRef,
  rowNodes,
  tabStop,
  recent,
  rows,
  other,
  hidden,
  expanded,
  cwd,
  homeDir,
  browsing,
  onExpand,
  onBrowse,
  onPick,
}: {
  listRef: React.RefObject<HTMLDivElement | null>;
  /** Where each row's button is kept, by directory. */
  rowNodes: Map<string, HTMLButtonElement>;
  /** The row Tab lands on. */
  tabStop: string | null;
  recent: RecentDirectory[];
  rows: RecentDirectory[];
  other: string | null;
  hidden: number;
  expanded: boolean;
  cwd: string;
  homeDir: string;
  browsing: boolean;
  onExpand: () => void;
  onBrowse: () => void;
  onPick: (path: string) => void;
}) {
  const { t } = useTranslation();
  const keys = IS_MAC ? "⌥↑↓" : "Alt+↑↓";
  return (
    <div data-recent-directories="">
      {recent.length > 0 && (
        <div className="mb-1.5 flex items-baseline justify-between gap-3 max-md:hidden">
          <CapsLabel>{t("recent directories")}</CapsLabel>
          <span
            className="font-mono text-2xs text-faint"
            title={t("Alt+↑/↓ (or ↑/↓ while the message is empty) moves the pick; Enter sends")}
          >
            {t("{{keys}} to switch", { keys })}
          </span>
        </div>
      )}
      {recent.length === 0 && (
        <p className="mb-2 font-mono text-2xs text-faint">{t("no sessions on this device yet — choose a directory to start in")}</p>
      )}
      <div ref={listRef} role="radiogroup" aria-label={t("working directory")} className="flex flex-col gap-px rounded-md border border-border bg-tray p-px">
        {rows.map((dir) => (
          <DirectoryRow
            key={dir.cwd}
            path={dir.cwd}
            homeDir={homeDir}
            on={dir.cwd === cwd}
            tabStop={dir.cwd === tabStop}
            nodes={rowNodes}
            time={formatRelative(dir.lastActivity)}
            title={`${dir.cwd} · ${dir.sessions === 1 ? t("1 session") : t("{{n}} sessions", { n: dir.sessions })}`}
            onPick={onPick}
          />
        ))}
        {/* A directory typed or browsed to, where no session ran yet: it is the pick, so it shows as one. */}
        {other && <DirectoryRow path={other} homeDir={homeDir} on tabStop={other === tabStop} nodes={rowNodes} title={other} onPick={onPick} />}
      </div>
      <div className="mt-1.5 flex items-center justify-between gap-2">
        {hidden > 0 || expanded ? (
          <button
            type="button"
            aria-expanded={expanded}
            onClick={onExpand}
            className="-ml-1.5 h-7 cursor-pointer rounded-sm px-2 text-xs text-muted hover:bg-hover hover:text-fg max-md:h-9"
          >
            {expanded ? t("show fewer") : t("show all ({{n}})", { n: recent.length })}
          </button>
        ) : <span />}
        <button
          type="button"
          aria-expanded={browsing}
          onClick={onBrowse}
          className="-mr-1.5 h-7 cursor-pointer rounded-sm px-2 text-xs text-muted hover:bg-hover hover:text-fg max-md:h-9"
        >
          {t("choose another directory…")}
        </button>
      </div>
      {(browsing || recent.length === 0) && <OtherDirectory start={cwd.trim()} onPick={onPick} />}
    </div>
  );
}

/** One directory, one line: the radio, its name, where it is (cut in the middle), when it was last used. */
function DirectoryRow({
  path,
  homeDir,
  on,
  tabStop,
  nodes,
  time,
  title,
  onPick,
}: {
  path: string;
  homeDir: string;
  on: boolean;
  tabStop: boolean;
  nodes: Map<string, HTMLButtonElement>;
  time?: string;
  title: string;
  onPick: (path: string) => void;
}) {
  const { name, head, tail } = directoryLabel(path, homeDir);
  return (
    <button
      type="button"
      role="radio"
      aria-checked={on}
      tabIndex={tabStop ? 0 : -1}
      ref={(node) => {
        if (node) nodes.set(path, node);
        else nodes.delete(path);
      }}
      data-directory={path}
      title={title}
      onClick={() => onPick(path)}
      className={cn(
        // Concentric 4px rows inside 6px border+p-px list frame (6 = 4 + 2).
        "relative flex h-9 w-full min-w-0 cursor-pointer items-center gap-2.5 rounded-sm px-3 text-left transition-colors max-md:h-11",
        on ? "bg-selected text-fg" : "hover:bg-hover",
      )}
    >
      <RadioMark on={on} />
      <span className="max-w-[60%] shrink-0 truncate text-[13px] font-medium text-fg max-md:text-sm">{name}</span>
      <span className="flex min-w-0 flex-1 font-mono text-2xs text-faint">
        <span className="truncate">{head}</span>
        <span className="max-w-[75%] shrink-0 truncate">{tail}</span>
      </span>
      {time && <span className="shrink-0 font-mono text-2xs text-faint tabular-nums">{time}</span>}
    </button>
  );
}

/** Any other directory: a path typed in, or the folder browser. */
function OtherDirectory({ start, onPick }: { start: string; onPick: (path: string) => void }) {
  const { t } = useTranslation();
  const [typed, setTyped] = useState("");
  return (
    <div data-other-directory="" className="mt-1">
      <form
        className="flex gap-1"
        onSubmit={(e) => {
          e.preventDefault();
          if (typed.trim()) onPick(typed.trim());
        }}
      >
        <Input
          value={typed}
          onChange={(e) => setTyped(e.target.value)}
          placeholder="/path/to/project"
          aria-label={t("working directory")}
          spellCheck={false}
          autoComplete="off"
          className="font-mono text-2xs"
        />
        <button
          type="submit"
          disabled={!typed.trim()}
          className="h-8 shrink-0 rounded-sm border border-border-strong px-2.5 font-mono text-2xs text-fg hover:bg-hover disabled:opacity-40"
        >
          {t("use")}
        </button>
      </form>
      <DirBrowser start={start} onPick={onPick} />
    </div>
  );
}

/**
 * The working directory, as a tray chip: the one the session starts in. It is
 * chosen in the list under the composer, so the chip takes you there.
 */
export function DirectoryChip({ cwd, onShow, disabled }: { cwd: string; onShow: () => void; disabled: boolean }) {
  const { t } = useTranslation();
  return (
    <button
      type="button"
      disabled={disabled}
      onClick={onShow}
      title={cwd ? `${t("working directory")}: ${cwd}` : t("working directory")}
      aria-label={t("working directory")}
      data-chip="directory"
      className={cn(TRAY_CHIP_CLASS, "max-w-48 cursor-pointer")}
    >
      <FolderIcon aria-hidden="true" className="size-4 shrink-0 text-faint" />
      <span className="truncate">{cwd ? basename(cwd) || cwd : t("working directory")}</span>
      <CaretDownIcon aria-hidden="true" className="size-3 shrink-0 text-faint max-md:hidden" />
    </button>
  );
}
