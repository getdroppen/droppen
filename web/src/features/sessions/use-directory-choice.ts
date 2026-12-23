/*
 * Which directory a session starts in: the pick among the directories this
 * device's sessions ran in, or any other, moved by hand or by the arrow keys.
 * Drawn by `directory-list.tsx`.
 */
import { useQuery } from "@tanstack/react-query";
import { useLayoutEffect, useMemo, useRef, useState, type RefObject } from "react";
import { useFeedSessions, useFeedSettings } from "@/app/global-feed";
import { isImeKeydown } from "@/lib/ime";
import { useApi, useMachine } from "@/lib/machines/context";
import { mq } from "@/lib/machines/query";
import { directoryRows, inTempDir, recentDirectories, startingDirectory, stepDirectory } from "./new-session";

export function useDirectoryChoice({
  initial,
  composerRegion,
  wide,
}: {
  /** The directory picked before (a draft's), or null for the latest one used. */
  initial: string | null;
  /** Around the composer, whose field takes the focus after a pick. */
  composerRegion: RefObject<HTMLElement | null>;
  /** Not a phone: there the focus would raise the keyboard over the list. */
  wide: boolean;
}) {
  const machine = useMachine();
  const api = useApi();
  const [cwdPick, setCwdPick] = useState<string | null>(initial);
  const [browsing, setBrowsing] = useState(false);
  const [expanded, setExpanded] = useState(false);
  const listRef = useRef<HTMLDivElement>(null);
  // Each row on screen, by its directory: to focus or scroll to.
  const rowNodes = useRef(new Map<string, HTMLButtonElement>());

  const sessions = useFeedSessions();
  // The directories no longer on the device: a worktree since removed, a
  // temporary repository cleaned up. Their sessions stay in the list, but
  // nothing can start there. Until the device answers, or when it cannot
  // (an older server), every directory is offered.
  const { data: goneList } = useQuery({
    queryKey: mq(machine, "gone-cwds"),
    queryFn: async () => (await api.GET("/api/sessions/gone-cwds")).data ?? { cwds: [] },
    staleTime: 30_000,
  });
  const gone = useMemo(() => new Set(goneList?.cwds), [goneList]);
  const settings = useFeedSettings();
  const homeDir = settings?.homeDir ?? "";
  // Nor scratch space under the device's temporary directories, gone or not.
  const tempDirs = settings?.tempDirs;
  const recent = useMemo(
    () => recentDirectories(sessions, Infinity, (dir) => gone.has(dir) || inTempDir(dir, tempDirs ?? [])),
    [sessions, gone, tempDirs],
  );
  const cwd = startingDirectory(cwdPick, recent);
  const shown = directoryRows(recent, cwd, expanded);
  const onScreen = [...shown.rows.map((dir) => dir.cwd), ...(shown.other ? [shown.other] : [])];
  // The one row Tab lands on, as in any radio group: the pick, else the first.
  const tabStop = onScreen.includes(cwd) ? cwd : (onScreen[0] ?? null);

  // Where the pick went: its row brought into view, and — when the pick was
  // made in the list by keyboard — focused, as a radio group's next item is.
  // The intent names its row: an effect still pending from the pick before
  // (keys pressed faster than effects run) leaves it to the right one.
  const reveal = useRef<{ path: string; focus: boolean } | null>(null);
  // In the commit that draws the pick, so the focus moves with the mark.
  useLayoutEffect(() => {
    const intent = reveal.current;
    if (!intent || intent.path !== cwd) return;
    reveal.current = null;
    const row = rowNodes.current.get(cwd);
    row?.scrollIntoView?.({ block: "nearest" });
    if (intent.focus) row?.focus({ preventScroll: true });
  }, [cwd]);

  const composerField = () => composerRegion.current?.querySelector?.<HTMLTextAreaElement>("[data-composer] textarea") ?? null;

  /** A row clicked or typed in: the pick, and on a desktop the message next. */
  const pick = (path: string) => {
    setCwdPick(path);
    setBrowsing(false);
    // Not on a phone: there it would raise the keyboard over the list.
    if (wide) composerField()?.focus();
  };

  // ↑/↓ move the pick among the rows on screen: in the list as in any radio
  // group, and from the composer with Alt (⌥) — or alone while nothing is
  // typed, when the caret has nowhere to go. Enter stays send.
  const onKeyDown = (event: React.KeyboardEvent, { busy, untyped }: { busy: boolean; untyped: boolean }) => {
    if (event.key !== "ArrowUp" && event.key !== "ArrowDown") return;
    if (isImeKeydown(event) || event.metaKey || event.ctrlKey || event.shiftKey || busy) return;
    const target = event.target as HTMLElement;
    const inList = target.getAttribute("role") === "radio" && !!listRef.current?.contains(target);
    const inComposer = target.tagName === "TEXTAREA" && !!composerRegion.current?.contains(target);
    if (!inList && !(inComposer && (event.altKey || untyped))) return;
    event.preventDefault();
    const next = stepDirectory(onScreen, cwd, event.key === "ArrowDown" ? 1 : -1);
    if (!next) return;
    reveal.current = { path: next, focus: inList };
    setCwdPick(next);
  };

  /** The folder chip: the list is where the directory is chosen — bring it into view, on the pick. */
  const showList = () => {
    const row = tabStop === null ? undefined : rowNodes.current.get(tabStop);
    if (!row) return;
    row.scrollIntoView?.({ block: "nearest" });
    row.focus({ preventScroll: true });
  };

  return {
    cwd,
    cwdPick,
    setCwdPick,
    onKeyDown,
    showList,
    /** `DirectoryList`'s props. */
    list: {
      listRef,
      rowNodes: rowNodes.current,
      tabStop,
      recent,
      rows: shown.rows,
      other: shown.other,
      hidden: shown.hidden,
      expanded,
      cwd,
      homeDir,
      browsing,
      onExpand: () => setExpanded((open) => !open),
      onBrowse: () => setBrowsing((open) => !open),
      onPick: pick,
    },
  };
}
