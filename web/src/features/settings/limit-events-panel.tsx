import { useQuery } from "@tanstack/react-query";
import { CheckIcon, CaretRightIcon, CopyIcon, ArrowsClockwiseIcon } from "@phosphor-icons/react";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Spinner } from "@/components/ui/spinner";
import { SETTINGS_GROUP_BOX_CLASS, SettingsColumn, SettingsHint, SettingsNote } from "@/features/settings/layout";
import {
  formatRestUntil,
  limitEventsKey,
  restLabel,
  restSignal,
  restTone,
  type AccountLimitEvent,
} from "@/features/accounts/account-rest";
import type { Account } from "@/features/accounts/use-accounts";
import { useCopy } from "@/lib/clipboard";
import { cn } from "@/lib/cn";
import { formatExactTime, formatTime } from "@/lib/format";
import { useApi, useMachine } from "@/lib/machines/context";

/** How many events the panel asks for; the server keeps them newest first. */
const LIMIT_EVENTS_SHOWN = 100;

/** How often an open panel re-reads the log. */
const LIMIT_EVENTS_REFRESH_MS = 60_000;

function CopyRaw({ text }: { text: string }) {
  const { t } = useTranslation();
  const { copied, copy } = useCopy();
  return (
    <Button
      variant="ghost"
      title={copied ? t("copied") : t("copy")}
      aria-label={t("copy")}
      onClick={() => copy(text)}
      className="size-6 shrink-0 p-0"
    >
      {copied ? <CheckIcon data-signal="ok" className="size-3 text-ok" /> : <CopyIcon className="size-3" />}
    </Button>
  );
}

function LimitEventRow({ event, accountName }: { event: AccountLimitEvent; accountName: string }) {
  const { t } = useTranslation();
  const exact = formatExactTime(event.observedAt) || event.observedAt;
  return (
    <li className="px-3 py-3 md:px-4">
      <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
        <span
          className="max-w-64 truncate text-xs font-semibold text-fg"
          title={event.accountId ?? t("local login")}
        >
          {accountName}
        </span>
        <span
          data-signal={restSignal(event.class)}
          className={cn(
            "inline-flex items-center px-1.5 py-0.5 font-mono text-2xs leading-4 whitespace-nowrap",
            restTone(event.class),
          )}
        >
          {restLabel(event, t)}
        </span>
        <Badge variant={event.source.startsWith("codex") ? "codex" : "claude"}>{event.source}</Badge>
        {event.model && (
          <span className="max-w-48 truncate font-mono text-2xs text-muted" title={event.model}>
            {event.model}
          </span>
        )}
        <div className="ml-auto flex flex-wrap items-center gap-x-2 gap-y-1">
          {event.untilAt && (
            <span
              className="font-mono text-2xs tabular-nums text-muted"
              title={formatExactTime(event.untilAt) || event.untilAt}
            >
              {t("rest until {{at}}", { at: formatRestUntil(event.untilAt) })}
            </span>
          )}
          <span
            className="shrink-0 font-mono text-2xs tabular-nums text-faint"
            title={event.sessionId ? `${exact}\n${t("session: {{id}}", { id: event.sessionId })}` : exact}
          >
            {formatTime(event.observedAt) || event.observedAt}
          </span>
          <CopyRaw text={event.raw} />
        </div>
      </div>
      {/*
        The whole message, wrapped rather than clipped: collecting the CLIs'
        real wording is what this log is for.
      */}
      <pre className="mt-2 rounded-sm border border-border bg-raised px-2.5 py-1.5 font-mono text-2xs leading-4 break-words whitespace-pre-wrap text-fg select-text">
        {event.raw}
      </pre>
    </li>
  );
}

/**
 * The limit messages CLI turns produced, newest first, exactly as the CLI
 * printed them. Collapsed by default; the count is read once so the header
 * says whether there is anything to open, and an open panel refreshes itself.
 */
export function LimitEventsPanel({
  accounts,
  scope,
  className,
}: {
  accounts: Account[];
  /** Optional scope label shown above the disclosure when rendered as a shared strip between CLI providers. */
  scope?: string;
  className?: string;
}) {
  const machine = useMachine();
  const api = useApi();
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);

  const events = useQuery({
    queryKey: limitEventsKey(machine),
    queryFn: async () => {
      const res = await api.GET("/api/accounts/limit-events", {
        params: { query: { limit: LIMIT_EVENTS_SHOWN } },
      });
      // A server older than the log answers 404; say so instead of an empty list.
      if (!res.data) throw new Error(`HTTP ${res.response.status}`);
      return res.data;
    },
    staleTime: 30_000,
    refetchInterval: open ? LIMIT_EVENTS_REFRESH_MS : false,
  });

  const nameOf = (accountId: string | null): string => {
    if (accountId === null) return t("local login");
    return accounts.find((a) => a.id === accountId)?.label ?? accountId.slice(0, 8);
  };

  const list = events.data?.events ?? [];

  return (
    <div data-limit-log="" className={cn(SETTINGS_GROUP_BOX_CLASS, "mt-6", className)}>
      <div className="px-3 py-2.5 md:px-4">
        {scope && (
          <div className="mb-1">
            <span data-label="" className="block text-ui font-semibold text-fg first-letter:uppercase">
              {scope}
            </span>
          </div>
        )}
        <div className="flex items-center justify-between gap-2">
          <Button
            variant="ghost"
            aria-expanded={open}
            onClick={() => setOpen((v) => !v)}
            className={cn("-ml-2 h-7 px-2 text-xs font-medium", scope ? "text-fg" : "text-muted hover:text-fg")}
          >
            <CaretRightIcon className={cn("size-3 shrink-0 transition-transform", open && "rotate-90")} />
            {t("limit log")}
            <span className="font-mono text-2xs tabular-nums text-faint">
              {events.isPending ? "…" : events.isError ? "?" : list.length}
            </span>
          </Button>
          {open && (
            <Button
              variant="ghost"
              title={t("refresh")}
              aria-label={t("refresh")}
              disabled={events.isFetching}
              onClick={() => void events.refetch()}
              className="size-7 p-0"
            >
              <ArrowsClockwiseIcon className={cn("size-3.5", events.isFetching && "animate-spin")} />
            </Button>
          )}
        </div>
        {open && (
          <div className="mt-2">
            <SettingsColumn>
              <SettingsHint>
                {t("The last {{n}} limit messages CLI turns produced, newest first, as the CLI printed them.", {
                  n: LIMIT_EVENTS_SHOWN,
                })}
              </SettingsHint>
            </SettingsColumn>
            {events.isPending && <Spinner className="mt-2" />}
            {events.isError && (
              <SettingsNote as="p" mono={false} tone="danger" className="mt-2 text-xs">
                {t("limit log unavailable: {{msg}}", { msg: events.error.message })}
              </SettingsNote>
            )}
          </div>
        )}
      </div>
      {open && events.isSuccess && list.length === 0 && (
        <p className="border-t border-border px-3 py-3 text-xs text-muted md:px-4">{t("no limit messages recorded yet")}</p>
      )}
      {open && list.length > 0 && (
        <ul className="divide-y divide-border border-t border-border">
          {list.map((event) => (
            <LimitEventRow key={event.id} event={event} accountName={nameOf(event.accountId)} />
          ))}
        </ul>
      )}
    </div>
  );
}
