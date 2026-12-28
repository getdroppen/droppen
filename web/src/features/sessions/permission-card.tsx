import { useMutation } from "@tanstack/react-query";
import { CircleNotchIcon, ShieldWarningIcon, XIcon } from "@phosphor-icons/react";
import { useCallback, useEffect, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { useInterval } from "usehooks-ts";
import { ApiError, errorText } from "@/api/errors";
import type { components } from "@/api/schema";
import { countdownTick, ROTATION_NOTICE_SECONDS } from "@/features/accounts/session-rotation";
import { cn } from "@/lib/cn";
import { formatExactTime, formatTime } from "@/lib/format";
import { useApi, useMachine } from "@/lib/machines/context";
import { usePaneVisible } from "@/lib/pane-visibility";
import {
  clearSessionBeatenDecisions,
  confirmDecision,
  DecisionRefusedOpen,
  DecisionTimedOut,
  DecisionUnconfirmed,
  dismissBeatenDecision,
  lookAgain,
  noteRecord,
  noteRefused,
  releaseDecision,
  sendDecision,
  takeDecision,
  useBeatenDecision,
  useDecided,
  useDecisionInFlight,
  useDecisionTurnedDown,
  useDecisionUnconfirmed,
  useSessionBeatenDecisions,
  type DecisionRoute,
  type DecisionTarget,
  type Unconfirmed,
} from "./decision-flight";
import {
  alwaysAllowNote,
  beatenPermissionText,
  effectivePermission,
  hasRejectOption,
  permissionOptionLabel,
  permissionReasonText,
  selectedOptionName,
  settledPermissionOf,
  type PermissionOptionKind,
  type SessionPermission,
} from "./session-permissions";

type Source = components["schemas"]["Source"];

export interface PermissionSession {
  source: Source;
  id: string;
}

// `look`: no decision, a look at what became of one that went unanswered.
type Decision = { kind: "select"; optionId: string } | { kind: "cancel" } | { kind: "look" };
type PermissionTarget = DecisionTarget & { source: Source };

/** Why decisions wait, said on the card; and, when there is one, what reading again is (`retry`). */
export interface PermissionHold {
  note: string;
  retry?: () => void;
}

/** Auto-dismiss timing for beaten-permission notices (tests override for speed). */
export const beatenNoticeTiming = { seconds: ROTATION_NOTICE_SECONDS, tickMs: 1000 };

function BeatenPermissionNotice({
  requestId,
  record,
  ownDoubt,
  onDismiss,
}: {
  requestId: string;
  record: SessionPermission;
  ownDoubt: boolean;
  onDismiss?: () => void;
}) {
  const { t } = useTranslation();
  const [left, setLeft] = useState(() => beatenNoticeTiming.seconds);
  const [held, setHeld] = useState(false);
  const paneVisible = usePaneVisible();

  useInterval(() => {
    const visible = document.visibilityState === "visible";
    setLeft((n) => countdownTick(n, { visible, held: false }));
  }, onDismiss && !held && paneVisible ? beatenNoticeTiming.tickMs : null);

  useEffect(() => {
    if (left === 0) onDismiss?.();
  }, [left, onDismiss]);

  return (
    <div
      data-permission-beaten={requestId}
      data-signal="warn"
      onPointerEnter={() => setHeld(true)}
      onPointerLeave={() => setHeld(false)}
      className="relative flex items-center gap-2 overflow-hidden rounded-md border border-border bg-warn/7 px-3.5 py-2 text-2xs leading-4 text-warn-fg"
    >
      <span aria-hidden="true" className="pointer-events-none absolute inset-y-1.5 left-0 w-0.5 bg-warn" />
      <span className="min-w-0 flex-1 break-words">
        <span className="font-medium">{beatenPermissionText(record, t, ownDoubt)}</span>
        {record.title && <span className="ml-1.5 font-mono text-muted">{record.title}</span>}
      </span>
      {onDismiss && (
        <button
          type="button"
          aria-label={t("dismiss")}
          title={held ? t("dismiss") : t("closes by itself in {{n}} s", { n: left })}
          onClick={onDismiss}
          onFocus={() => setHeld(true)}
          onBlur={() => setHeld(false)}
          className="flex h-5 min-w-5 shrink-0 items-center justify-center rounded-sm px-1 font-mono text-2xs tabular-nums text-muted hover:bg-hover hover:text-fg pointer-coarse:-my-2.5 pointer-coarse:-mr-2 pointer-coarse:min-h-11 pointer-coarse:min-w-11 max-md:-my-2.5 max-md:-mr-2 max-md:min-h-11 max-md:min-w-11"
        >
          {held ? <XIcon className="size-3" /> : <span data-countdown="">{left}</span>}
        </button>
      )}
    </div>
  );
}

/**
 * Every pending tool permission prompt for the current session, docked above
 * the composer so it is immediately actionable on phone and desktop alike.
 */
export function PendingPermissions({
  permissions,
  source,
  session,
  hold = null,
}: {
  permissions: readonly SessionPermission[];
  /** Session provider source, passed even when `session` is absent (e.g. read-only copy). */
  source?: Source;
  /** Where to send a decision; absent where the session cannot be reached, and the prompts are only shown. */
  session?: PermissionSession;
  /** Decisions wait, and the cards say why: whether the session can take one is not known yet. */
  hold?: PermissionHold | null;
}) {
  const { t } = useTranslation();
  const machine = useMachine();
  const beatenAll = useSessionBeatenDecisions<SessionPermission>(machine, "permission", session);
  const pendingIds = useMemo(() => new Set(permissions.map((p) => p.requestId)), [permissions]);
  const beaten = useMemo(() => beatenAll.filter((entry) => !pendingIds.has(entry.requestId)), [beatenAll, pendingIds]);
  // Clear beaten permission notices when switching away from or leaving the session.
  useEffect(() => {
    if (!session) return;
    const current = { source: session.source, id: session.id };
    return () => clearSessionBeatenDecisions(machine, "permission", current);
  }, [machine, session?.source, session?.id]);
  const dismiss = useCallback(
    (requestId: string) => {
      if (!session) return;
      dismissBeatenDecision({ machine, kind: "permission", source: session.source, id: session.id, requestId });
    },
    [machine, session?.source, session?.id],
  );
  const active = permissions.length > 0 || beaten.length > 0;
  return (
    <div data-permissions-dock="" className={active ? "flex flex-col gap-2 px-4 pt-2 max-md:px-2" : undefined}>
      {/* Keep role="status" around only the static notice sentences so the ticking countdown button never causes screen readers to re-announce every second. */}
      <div role="status" aria-live="polite" data-permissions-status="" className="sr-only">
        {beaten.map(({ requestId, record, ownDoubt }) => (
          <span key={requestId}>{beatenPermissionText(record, t, ownDoubt)}</span>
        ))}
      </div>
      {beaten.map(({ requestId, record, ownDoubt }) => (
        <BeatenPermissionNotice
          key={requestId}
          requestId={requestId}
          record={record}
          ownDoubt={ownDoubt}
          onDismiss={session ? () => dismiss(requestId) : undefined}
        />
      ))}
      {permissions.map((permission) => (
        <PermissionCard key={permission.requestId} record={permission} source={source ?? session?.source} session={session} hold={hold} />
      ))}
    </div>
  );
}

/**
 * One interactive tool permission card, wired to the device API.
 */
export function PermissionCard({
  record,
  source,
  session,
  hold = null,
}: {
  record: SessionPermission;
  source?: Source;
  session?: PermissionSession;
  hold?: PermissionHold | null;
}) {
  const { t } = useTranslation();
  const api = useApi();
  const machine = useMachine();
  // The request this card decides, shared with every other card of it (another
  // pane, this one remounted): taken as a decision is sent, given back once it
  // settles. The card greys out only at the next render, and a press before
  // that — a double tap, Allow then Deny — would be a second, contradicting POST.
  const target = useMemo<PermissionTarget | null>(
    () => (session ? { machine, kind: "permission" as const, source: session.source, id: session.id, requestId: record.requestId } : null),
    [machine, session?.source, session?.id, record.requestId],
  );
  const busy = useDecisionInFlight(target);
  const unconfirmed = useDecisionUnconfirmed(target);
  // Said by whichever card of the request is drawn, not only the one that sent it.
  const turnedDown = useDecisionTurnedDown(target);
  const beaten = useBeatenDecision<SessionPermission>(target);
  const local = useDecided<SessionPermission>(target);
  // What the session's own state lists: decided may be a decision the device takes back, pending again is it taken back.
  const listedOpen = record.state === "pending";
  useEffect(() => {
    if (target) noteRecord(target, listedOpen);
  }, [target, listedOpen]);
  // Where a decision that went unanswered is looked up: the device's list of the session's prompts.
  const route = (target: PermissionTarget): DecisionRoute<SessionPermission> => ({
    look: async (signal) => {
      const res = await api.GET("/api/sessions/{source}/{id}/permissions", {
        params: { path: { source: target.source, id: target.id } },
        signal,
      });
      if (!res.data) throw new ApiError(res.error);
      return res.data.permissions.find((permission) => permission.requestId === target.requestId) ?? null;
    },
    open: (permission) => permission.state === "pending",
  });
  const decide = useMutation({
    // Never paused while the browser says it is offline, to go later on its
    // own, past every card and every change since: it goes, or fails, now.
    networkMode: "always",
    // What to decide travels with the decision: never the card's props at the time it lands.
    mutationFn: async ({ target, decision }: { target: PermissionTarget; decision: Decision }) => {
      if (decision.kind === "look") return lookAgain(target, route(target));
      try {
        return await sendDecision(
          target,
          async (signal) => {
            const res = await api.POST("/api/sessions/{source}/{id}/permissions/{requestId}", {
              params: { path: { source: target.source, id: target.id, requestId: target.requestId } },
              body: decision.kind === "select" ? { optionId: decision.optionId } : { cancel: true },
              signal,
            });
            if (res.error || !res.data) throw new ApiError(res.error);
            return res.data.permission;
          },
          route(target),
          (error) => settledPermissionOf(error) !== null,
        );
      } catch (error) {
        // Recorded in mutationFn so it still lands if the card already unmounted on a live state update.
        const settled = settledPermissionOf(error);
        if (settled) noteRefused(target, settled);
        throw error;
      }
    },
    onSuccess: (settled, { target }) => confirmDecision(target, settled),
    // The mutation's own, not the call's: it runs with the card gone too.
    onSettled: (_data, _error, { target }) => releaseDecision(target),
  });
  const send = (decision: Decision) => {
    const look = decision.kind === "look";
    if ((hold && !look) || !target || !takeDecision(target, look)) return;
    try {
      decide.mutate({ target, decision });
    } catch {
      // It never started: the request is given back, as a failed decision gives it.
      releaseDecision(target);
    }
  };
  const permission = effectivePermission(record, local) ?? record;
  const failure = decide.error;
  const refusal = turnedDown
    ? t("the device turned this down, and shows it open again")
    : !failure || settledPermissionOf(failure) || failure instanceof DecisionUnconfirmed || failure instanceof DecisionRefusedOpen
      ? null
      : failure instanceof DecisionTimedOut
        ? t("the device did not answer in time, and still shows this open")
        : errorText(failure);
  return (
    <PermissionCardView
      permission={permission}
      source={source ?? session?.source}
      busy={busy}
      hold={hold}
      unconfirmed={unconfirmed}
      beaten={beaten ? beatenPermissionText(beaten.record, t, beaten.ownDoubt) : null}
      error={refusal}
      onSelect={session ? (optionId) => send({ kind: "select", optionId }) : undefined}
      onCancel={session ? () => send({ kind: "cancel" }) : undefined}
      onLookAgain={() => send({ kind: "look" })}
    />
  );
}

function optionClass(kind: PermissionOptionKind): string {
  switch (kind) {
    case "allow_once":
      return "bg-fg text-bg font-medium hover:bg-fg/85";
    case "allow_always":
      return "border border-border-strong bg-bg text-fg font-medium hover:bg-hover";
    case "reject_once":
    case "reject_always":
      return "border border-border bg-bg text-danger hover:bg-hover";
    default:
      return "border border-border bg-bg text-fg hover:bg-hover";
  }
}

/**
 * Pure presentation of a tool permission prompt, testable without a server.
 */
export function PermissionCardView({
  permission,
  source,
  busy = false,
  hold = null,
  unconfirmed = null,
  beaten = null,
  error = null,
  onSelect,
  onCancel,
  onLookAgain,
}: {
  permission: SessionPermission;
  /** Provider source; built-in localization and scope notes apply only to `claude` and `codex`. */
  source?: Source;
  busy?: boolean;
  /** Offered, not yet to be pressed, and why. */
  hold?: PermissionHold | null;
  /** A decision went unanswered and is not known to have gone ([`Unconfirmed`]): none is made until it is. */
  unconfirmed?: Unconfirmed | null;
  /** Notice shown when another device already settled this permission first. */
  beaten?: string | null;
  error?: string | null;
  onSelect?: (optionId: string) => void;
  onCancel?: () => void;
  onLookAgain?: () => void;
}) {
  const { t } = useTranslation();
  const open = permission.state === "pending" && onSelect !== undefined;
  const showCancel = open && onCancel !== undefined && !hasRejectOption(permission.options);
  const chosen = selectedOptionName(permission, t, source);
  const reason = permissionReasonText(permission, t, source);
  const alwaysNote = open ? alwaysAllowNote(permission.options, t, source) : null;

  return (
    <div
      data-permission={permission.state}
      data-permission-id={permission.requestId}
      data-signal="asking"
      className="relative overflow-hidden rounded-md border border-border bg-warn/7 px-3.5 py-2.5"
    >
      <span aria-hidden="true" className="pointer-events-none absolute inset-y-1.5 left-0 w-0.5 bg-warn" />
      <div className="mb-1.5 flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1 font-mono text-[10px] leading-[14px]">
        {open ? (
          <span
            data-signal="warn"
            className="inline-flex min-h-4 shrink-0 items-center gap-1 rounded-sm bg-warn px-1.5 py-0.5 leading-none font-semibold whitespace-nowrap text-on-signal"
          >
            <ShieldWarningIcon className="size-3 shrink-0" />
            {t("permission required")}
          </span>
        ) : null}
        <span data-label="" className="shrink-0 font-sans text-2xs font-medium text-fg">
          {t("Permission")}
        </span>
        {permission.toolName && (
          <span className="max-w-full rounded-sm border border-border bg-bg px-1.5 break-all text-muted">
            {permission.toolName}
          </span>
        )}
        {permission.createdAt && (
          <span className="ml-auto shrink-0 whitespace-nowrap tabular-nums text-faint">
            {formatTime(permission.createdAt)}
          </span>
        )}
      </div>

      <div className="flex min-w-0 flex-col gap-1.5">
        <div className="font-mono text-xs leading-5 font-medium break-words text-fg">{permission.title}</div>
        {reason && <div className="text-2xs leading-4 break-words text-muted">{reason}</div>}
        {permission.input && (
          <pre className="max-h-36 overflow-y-auto rounded-sm border border-border bg-raised px-2.5 py-1.5 font-mono text-2xs leading-4 break-words whitespace-pre-wrap text-fg select-text">
            {permission.input}
          </pre>
        )}

        {open ? (
          <>
            <fieldset
              disabled={busy || hold !== null || unconfirmed !== null}
              data-held={hold !== null || unconfirmed !== null || undefined}
              className="mt-0.5 flex flex-wrap items-center gap-1.5"
            >
              {permission.options.map((option) => (
                <button
                  key={option.id}
                  type="button"
                  data-permission-option={option.id}
                  data-permission-kind={option.kind}
                  onClick={() => onSelect!(option.id)}
                  className={cn(
                    "h-7 rounded-sm px-2.5 text-xs transition-colors disabled:cursor-not-allowed disabled:opacity-40 pointer-coarse:h-9",
                    optionClass(option.kind),
                  )}
                >
                  {permissionOptionLabel(option, t, source)}
                </button>
              ))}
              {showCancel && (
                <button
                  type="button"
                  data-permission-cancel=""
                  onClick={onCancel}
                  className="h-7 rounded-sm px-2.5 text-xs text-muted hover:bg-hover hover:text-fg disabled:opacity-40 pointer-coarse:h-9"
                >
                  {t("cancel")}
                </button>
              )}
              {busy && <CircleNotchIcon className="size-3 animate-spin text-muted" />}
            </fieldset>
            {alwaysNote && (
              <p data-permission-always-note="" className="text-2xs leading-4 text-muted">
                {alwaysNote}
              </p>
            )}
          </>
        ) : permission.state === "pending" ? (
          // Open, with nowhere here to send a decision: said so, not drawn as settled.
          <div data-settled="pending" className="font-mono text-[10px] text-warn-fg">
            ? {t("waiting for a decision")}
          </div>
        ) : (
          <div
            data-settled={permission.state}
            title={formatExactTime(permission.answeredAt) || undefined}
            className={cn(
              "font-mono text-[10px]",
              permission.state === "resolved" ? "text-ok/80" : "text-muted",
            )}
          >
            {permission.state === "resolved" ? "✓" : "⊘"}{" "}
            {[
              permission.state === "resolved"
                ? chosen ?? t("decided")
                : t("cancelled"),
              permission.answeredBy,
              formatTime(permission.answeredAt),
            ]
              .filter((part): part is string => !!part)
              .join(" · ")}
          </div>
        )}

        {open && hold && (
          <p data-permission-hold="" data-signal="warn" className="font-mono text-2xs leading-4 break-words text-warn-fg">
            {hold.note}
            {hold.retry && (
              <button type="button" data-permission-retry="" onClick={hold.retry} className="ml-2 underline hover:text-fg">
                {t("retry")}
              </button>
            )}
          </p>
        )}
        {open && unconfirmed !== null && (
          <p data-permission-unconfirmed="" data-signal="warn" className="font-mono text-2xs leading-4 break-words text-warn-fg">
            {unconfirmed === "seen"
              ? t("the device lists this as decided, but the session has not said so yet")
              : t("the device did not answer, and could not say whether it took the decision")}
            {onLookAgain && (
              <button type="button" data-permission-look="" disabled={busy} onClick={onLookAgain} className="ml-2 underline hover:text-fg disabled:opacity-40">
                {t("check again")}
              </button>
            )}
          </p>
        )}
        {error && (
          <p data-signal="failed" className="font-mono text-2xs leading-4 break-words text-danger">
            {t("send failed:")} {error}
          </p>
        )}
      </div>
      <div role="status" aria-live="polite">
        {!open && permission.state !== "pending" && beaten && (
          <p data-permission-beaten={permission.requestId} data-signal="warn" className="mt-1.5 font-mono text-2xs leading-4 break-words text-warn-fg">
            {beaten}
          </p>
        )}
      </div>
    </div>
  );
}
