/*
 * Another session's words in this one's transcript, and Droppen's receipts
 * about one: a message signed by the session that sent it rather than by the
 * person, and a session's name as a link that opens it, with a card about it.
 *
 * Who a message is from is read off the envelope's `from` only — never off
 * its `from-name` or its body, which the sender wrote — and what the card says
 * about that session comes from this device's session list and its peek
 * (`GET /api/sessions/{source}/{id}/peek`), never from the message.
 */
import { Popover } from "@base-ui/react/popover";
import { PreviewCard } from "@base-ui/react/preview-card";
import { useQuery } from "@tanstack/react-query";
import { useCallback, useContext, useId, useMemo, useState, type MouseEvent, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { useMediaQuery } from "usehooks-ts";
import type { components } from "@/api/schema";
import { feedRow, useFeedConnected, useFeedSettings, useGlobalFeedSelector, type GlobalFeedState } from "@/app/global-feed";
import { Markdown } from "@/components/markdown";
import { SourceIcon } from "@/components/source-icon";
import { ActivityChipView } from "@/features/sessions/attention-badges";
import { MESSAGE_HEAD_CLASS } from "@/features/sessions/bubble-run";
import {
  sessionTargetOf,
  statusReceiptFacts,
  type CrossSessionMessage,
  type SessionTarget,
  type StatusReceipt,
} from "@/features/sessions/cross-session";
import { activityBadge } from "@/features/sessions/session-activity";
import { OpenSessionContext, sessionAddress, type OpenSessionNav, type TranscriptItem } from "@/features/sessions/transcript-context";
import { cn } from "@/lib/cn";
import { formatExactTime, formatMoment, formatRelative, formatTime, shortenHome } from "@/lib/format";
import { useApi, useMachine, useMachineInfo } from "@/lib/machines/context";
import { mq } from "@/lib/machines/query";

type SessionSummary = components["schemas"]["SessionSummary"];
type SessionPeek = components["schemas"]["SessionPeek"];

/** Sentinel title emitted by the Claude, Codex, and ACP backends when a session has no title yet. */
const UNTITLED_TITLE = "(untitled)";

function nonEmpty(value: string | null | undefined): string | null {
  const trimmed = value?.trim();
  return trimmed ? trimmed : null;
}

/** A session title worth showing in place of an envelope name, or `null` when blank or the untitled sentinel. */
export function usableTitle(title: string | null | undefined): string | null {
  const trimmed = nonEmpty(title);
  return trimmed && trimmed !== UNTITLED_TITLE ? trimmed : null;
}

/** The link look of a session's name: ink, underlined on hover, focus or while its card is open. */
const NAME_CLASS =
  "min-w-0 break-words text-fg decoration-1 underline-offset-2 hover:underline focus-visible:underline data-[popup-open]:underline";

/** The card's frame: the app's popover (bg, 1px strong rule, square, no shadow). */
const CARD_POPUP = "popup-motion w-72 max-w-[calc(100vw-2rem)] border border-border-strong bg-bg p-3 outline-none";

/**
 * A plain click on a session's link opens it the way this view opens
 * sessions (`OpenSessionContext`); a click with a modifier, or a middle click,
 * is the browser's, so a new tab gets the session's address.
 */
function followWith(nav: OpenSessionNav | null, target: SessionTarget) {
  return (event: MouseEvent<HTMLAnchorElement>) => {
    if (!nav || event.defaultPrevented || event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
    event.preventDefault();
    nav.open(target.source, target.id);
  };
}

/** The address of `target` in this view, or as the home writes it outside one. */
function hrefOf(nav: OpenSessionNav | null, target: SessionTarget): string {
  return nav ? nav.href(target.source, target.id) : sessionAddress(target.source, target.id);
}

/**
 * A session's name, as the message or the receipt names it: a link that
 * opens the session, with a card about it on hover or keyboard focus.
 *
 * A touch screen has no hover, so there a tap on the name opens the card,
 * with the way into the session on it; and a name no session of this device
 * answers to (another sender's own form) has nothing to follow, so its name
 * opens the card everywhere.
 *
 * Either card is named by its title for assistive technology. The hover card
 * is a supplement — the link itself opens the session — so it takes no focus;
 * while it is open the link is described by it, so its facts can be read out
 * from the link.
 */
export function SessionName({
  target,
  label,
  envelopeRef,
  className,
}: {
  /** The session the name stands for, as the envelope's ref says; `null` when none does. */
  target: SessionTarget | null;
  /** The session's display label: its current list title when usable, else the envelope's name or ref. */
  label: string;
  /** The ref as the envelope wrote it, for a card about a session the list does not have. */
  envelopeRef: string | null;
  className?: string;
}) {
  const nav = useContext(OpenSessionContext);
  const coarse = useMediaQuery("(pointer: coarse)", { defaultValue: false, initializeWithValue: false });
  const [open, setOpen] = useState(false);
  const titleId = useId();
  const cardId = useId();
  const card = <SessionCard target={target} label={label} envelopeRef={envelopeRef} titleId={titleId} cardId={cardId} />;
  if (target && !coarse) {
    return (
      <PreviewCard.Root open={open} onOpenChange={setOpen}>
        <PreviewCard.Trigger
          href={hrefOf(nav, target)}
          delay={400}
          closeDelay={200}
          onClick={followWith(nav, target)}
          aria-describedby={open ? cardId : undefined}
          data-session-name=""
          className={cn(NAME_CLASS, className)}
        >
          {label}
        </PreviewCard.Trigger>
        <PreviewCard.Portal>
          <PreviewCard.Positioner side="bottom" align="start" sideOffset={4} className="z-50 outline-none">
            <PreviewCard.Popup role="group" aria-labelledby={titleId} data-session-card-popup="" className={CARD_POPUP}>
              {card}
            </PreviewCard.Popup>
          </PreviewCard.Positioner>
        </PreviewCard.Portal>
      </PreviewCard.Root>
    );
  }
  return (
    <Popover.Root open={open} onOpenChange={setOpen}>
      <Popover.Trigger
        openOnHover={!coarse}
        delay={400}
        data-session-name=""
        className={cn(NAME_CLASS, "cursor-pointer text-left", className)}
      >
        {label}
      </Popover.Trigger>
      <Popover.Portal>
        <Popover.Positioner side="bottom" align="start" sideOffset={4} className="z-50 outline-none">
          {/* A dialog, as Base UI makes every popover, named by the card's title. */}
          <Popover.Popup aria-labelledby={titleId} data-session-card-popup="" className={CARD_POPUP}>
            {card}
          </Popover.Popup>
        </Popover.Positioner>
      </Popover.Portal>
    </Popover.Root>
  );
}

/**
 * What the peek says of `target`, or `null`: unknown, not this server's, a
 * server without the route, or a device shown from its copy. The card leaves
 * those rows out then; it never says why.
 */
function useSessionPeek(target: SessionTarget | null): SessionPeek | null {
  const api = useApi();
  const machine = useMachine();
  const { data } = useQuery({
    queryKey: mq(machine, "session-peek", target?.source ?? "", target?.id ?? ""),
    enabled: target !== null,
    queryFn: async () => {
      if (!target) return null;
      try {
        const res = await api.GET("/api/sessions/{source}/{id}/peek", { params: { path: { source: target.source, id: target.id } } });
        return res.data ?? null;
      } catch {
        return null;
      }
    },
    retry: false,
    staleTime: 30_000,
  });
  return data ?? null;
}

/** The title the list has for the session `ref` names, or `undefined`. */
function useTitleOf(ref: string | null | undefined): string | undefined {
  const machine = useMachine();
  const target = sessionTargetOf(ref);
  const source = target?.source;
  const id = target?.id;
  const select = useCallback(
    (state: GlobalFeedState) => (source && id ? feedRow(state, { machine, source, id })?.title : undefined),
    [machine, source, id],
  );
  return useGlobalFeedSelector(select);
}

/** The card about `target`, from the list and the peek; see {@link SessionCardView}. */
function SessionCard({
  target,
  label,
  envelopeRef,
  titleId,
  cardId,
}: {
  target: SessionTarget | null;
  label: string;
  envelopeRef: string | null;
  titleId?: string;
  cardId?: string;
}) {
  const { t, i18n } = useTranslation();
  const machine = useMachine();
  const nav = useContext(OpenSessionContext);
  const source = target?.source;
  const id = target?.id;
  const select = useCallback(
    (state: GlobalFeedState) => (source && id ? feedRow(state, { machine, source, id }) : undefined),
    [machine, source, id],
  );
  const row = useGlobalFeedSelector(select);
  const peek = useSessionPeek(target);
  const createdByTitle = useTitleOf(peek?.createdBy);
  const reportToTitle = useTitleOf(peek?.reportTo);
  const connected = useFeedConnected();
  const homeDir = useFeedSettings()?.homeDir ?? "";
  const info = useMachineInfo();
  // The list is the machine's word only while its feed is up and the page is on
  // the machine itself; otherwise it is as current as what it was last told.
  const stale = !connected || info.live !== "live";
  const asOf = info.copyAsOf ?? (info.state !== "online" ? info.since : null);
  const staleNote = stale ? (asOf ? t("as of {{time}}", { time: formatMoment(asOf, i18n.language) }) : t("may be out of date")) : null;
  const open = target ? (
    <a
      href={hrefOf(nav, target)}
      onClick={followWith(nav, target)}
      data-session-open=""
      className="flex h-7 items-center self-start border border-border-strong px-2.5 text-xs font-medium text-fg hover:bg-hover pointer-coarse:h-9"
    >
      {t("open session")}
    </a>
  ) : null;
  return (
    <SessionCardView
      label={label}
      envelopeRef={envelopeRef}
      target={target}
      row={row}
      peek={peek}
      createdBy={peek?.createdBy ? { ref: peek.createdBy, title: createdByTitle } : null}
      reportTo={peek?.reportTo ? { ref: peek.reportTo, title: reportToTitle } : null}
      homeDir={homeDir}
      staleNote={staleNote}
      open={open}
      titleId={titleId}
      cardId={cardId}
    />
  );
}

/** A lineage ref as the card names it: its session's title when usable, else the ref itself. */
function lineageName(lineage: { ref: string; title: string | undefined }): string {
  return usableTitle(lineage.title) ?? lineage.ref;
}

/**
 * The card itself, from what was found: exported for `web/test`, which draws
 * it without a list or a server.
 *
 * Its title is the session's current one; under it, what the session is
 * doing and what it runs on. A session the list does not have (archived,
 * removed, another sender's own) is shown by what its envelope said, and says
 * so. Rows the peek did not answer are left out.
 */
export function SessionCardView({
  label,
  envelopeRef,
  target,
  row,
  peek,
  createdBy,
  reportTo,
  homeDir = "",
  staleNote,
  open,
  titleId,
  cardId,
}: {
  label: string;
  envelopeRef: string | null;
  target: SessionTarget | null;
  row: SessionSummary | undefined;
  peek: SessionPeek | null;
  createdBy: { ref: string; title: string | undefined } | null;
  reportTo: { ref: string; title: string | undefined } | null;
  homeDir?: string;
  staleNote: string | null;
  open: ReactNode;
  /** The id of its title, which names the popup it is drawn in. */
  titleId?: string;
  /** The id of the card, which describes the link it hangs from. */
  cardId?: string;
}) {
  const { t } = useTranslation();
  const title = usableTitle(row?.title) ?? label;
  const source = row ? (row.source === "acp" && row.acpAgent ? `acp/${row.acpAgent}` : row.source) : (target?.source ?? null);
  const idle = row ? activityBadge(row).kind === "idle" : false;
  const model = peek?.model ? (peek.effort ? `${peek.model} · ${peek.effort}` : peek.model) : null;
  const facts: [string, ReactNode, string | undefined][] = [];
  if (model) facts.push([t("model"), model, model]);
  if (row?.cwd) facts.push([t("working directory"), shortenHome(row.cwd, homeDir), row.cwd]);
  if (createdBy) facts.push([t("started by"), lineageName(createdBy), createdBy.ref]);
  if (reportTo) facts.push([t("reports to"), lineageName(reportTo), reportTo.ref]);
  if (row?.updatedAt) facts.push([t("updated"), formatRelative(row.updatedAt), formatExactTime(row.updatedAt)]);
  return (
    <div id={cardId} data-session-card={row ? "listed" : "unlisted"} className="flex min-w-0 flex-col gap-2">
      <div className="min-w-0">
        <div id={titleId} className="line-clamp-2 text-xs font-semibold break-words text-fg" title={title}>
          {title}
        </div>
        <div className="mt-1 flex min-w-0 flex-wrap items-center gap-x-1.5 gap-y-0.5 font-mono text-2xs text-muted">
          {row && <ActivityChipView row={row} />}
          {idle && <span data-session-idle="">{t("idle")}</span>}
          {source && <span className="min-w-0 truncate">{source}</span>}
          {!row && envelopeRef && envelopeRef !== source && (
            <span className="min-w-0 truncate text-faint" title={envelopeRef}>
              {envelopeRef}
            </span>
          )}
        </div>
      </div>
      {facts.length > 0 && (
        <dl className="grid grid-cols-[auto_minmax(0,1fr)] gap-x-2 gap-y-0.5 font-mono text-2xs">
          {facts.map(([name, value, title]) => (
            <div key={name} className="contents">
              <dt className="whitespace-nowrap text-faint">{name}</dt>
              <dd className="min-w-0 truncate text-fg" title={title}>
                {value}
              </dd>
            </div>
          ))}
        </dl>
      )}
      {!row && <p className="font-mono text-2xs text-faint">{t("not in this device's session list")}</p>}
      {staleNote && <p className="font-mono text-2xs text-faint">{staleNote}</p>}
      {open}
    </div>
  );
}

/** The ACP agent the list says `target` runs on, as a word (stable while it is). */
function useAcpAgentOf(target: SessionTarget | null): string | null {
  const machine = useMachine();
  const source = target?.source;
  const id = target?.id;
  const select = useCallback(
    (state: GlobalFeedState) => (source === "acp" && id ? (feedRow(state, { machine, source, id })?.acpAgent ?? null) : null),
    [machine, source, id],
  );
  return useGlobalFeedSelector(select);
}

/**
 * A message another session sent this one: signed by that session — its
 * current title from this device's session list when usable, else the name
 * the envelope gave it, a link to it with a card on it, its CLI — never by
 * the person, and drawn without the person's raised band.
 *
 * In a bubble (the bubble transcript), its own bubble on the left, the side
 * of everyone but the reader; its head is the bubble's.
 */
export function PeerMessageRow({ item, message, inBubble }: { item: TranscriptItem; message: CrossSessionMessage; inBubble: boolean }) {
  const { t } = useTranslation();
  const target = useMemo(() => sessionTargetOf(message.ref), [message.ref]);
  const feedTitle = useTitleOf(message.ref);
  const acpAgent = useAcpAgentOf(target);
  const label = usableTitle(feedTitle) ?? nonEmpty(message.from) ?? nonEmpty(message.ref) ?? t("another session");
  const source = target ? (target.source === "acp" && acpAgent ? `acp/${acpAgent}` : target.source) : null;
  return (
    <div data-peer-message="" className={inBubble ? "py-1" : "border-b border-border px-4 pt-2 pb-2.5"}>
      <div data-peer-head="" className={MESSAGE_HEAD_CLASS}>
        {/* On the head's baseline: the name's, with the mark centred beside it. */}
        <span className="inline-flex min-w-0 items-baseline gap-1">
          {target && <SourceIcon source={target.source} acpAgent={acpAgent} className="size-3 shrink-0 self-center text-muted" />}
          <SessionName target={target} label={label} envelopeRef={message.ref} className="font-semibold" />
        </span>
        {source && <span className="shrink-0 text-muted">{source}</span>}
        {item.timestamp && <span className="ml-auto whitespace-nowrap tabular-nums text-faint">{formatTime(item.timestamp)}</span>}
      </div>
      <Markdown text={message.body} className={inBubble ? undefined : "max-w-none [&>*:not(div):not(pre)]:max-w-[48em]"} />
    </div>
  );
}

/**
 * A status receipt as Droppen's own system line rather than its XML: who, in
 * what state and for how long, what it is waiting on or stopped by, and the
 * first line it last said, in at most two lines. The session it is about is
 * named by a link to it, with its card — the session the envelope's `subject`
 * names, by its current title from this device's session list when usable,
 * else the name the envelope gives it, never the body's: without a `subject`
 * the name is only text. Colour only for state: an error or a lost process in
 * red, a wait or a loop limit in amber, the rest as quiet as any system line.
 */
export function PeerReceiptLine({
  receipt,
  subject,
  rowClass,
}: {
  receipt: StatusReceipt;
  /** The session the receipt is about, as its envelope names it. */
  subject: { ref: string; name: string | null } | null;
  rowClass: string;
}) {
  const { t } = useTranslation();
  const [, ...rest] = statusReceiptFacts(receipt, (key, values) => t(key, values));
  const ref = subject?.ref ?? null;
  const target = useMemo(() => sessionTargetOf(ref), [ref]);
  const subjectTitle = useTitleOf(ref);
  const name = subject
    ? (usableTitle(subjectTitle) ?? nonEmpty(subject.name) ?? subject.ref)
    : (nonEmpty(receipt.session.name) ?? receipt.session.ref);
  const last = receipt.lastLine?.text ? `${receipt.lastLine.text}${receipt.lastLine.truncated ? "…" : ""}` : null;
  const signal =
    receipt.event === "error" || receipt.event === "exit"
      ? "danger"
      : receipt.event === "waiting" || receipt.event === "loop_limit"
        ? "warn"
        : undefined;
  const tone = signal === "danger" ? "text-danger" : signal === "warn" ? "text-warn-fg" : "text-faint";
  const after = rest.join(" · ");
  return (
    <div data-status-receipt="" data-signal={signal} className={rowClass}>
      <span className={cn("line-clamp-2 font-mono text-2xs break-words", tone)}>
        {/* The ring drawn inside the name: the clamp's overflow would cut one outside it. */}
        {subject ? <SessionName target={target} label={name} envelopeRef={ref} className={cn(tone, "focus-visible:-outline-offset-2")} /> : name}
        {after ? ` · ${after}` : ""}
        {last ? ` — ${last}` : ""}
      </span>
    </div>
  );
}
