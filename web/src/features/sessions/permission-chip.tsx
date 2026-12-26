/*
 * The permission-mode chip for the composer card bar (30px rounded-sm trigger).
 *
 * Moved out of `composer-controls.tsx` and wired to `permissionStatus()` so
 * the closed trigger shows a pending amber dot (or live saving dot while
 * persisting) and the open dropdown marks the running mode ("In effect") and
 * the picked mode ("Pending") via the select's existing `hint` slot.
 */
import { useMutation, useQueryClient } from "@tanstack/react-query";
import { ShieldCheckIcon, ShieldWarningIcon } from "@phosphor-icons/react";
import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { ApiError, errorText } from "@/api/errors";
import type { components } from "@/api/schema";
import { LiveDot } from "@/components/live-dot";
import { isDynamicCatalogSource } from "@/features/accounts/providers";
import { ComposerSelect, type useComposerChoice } from "@/features/sessions/composer-controls";
import { withCliPermissionHint } from "@/features/sessions/permission-hints";
import {
  DANGER_PERMISSIONS,
  formatPermissionNotice,
  permissionStatus,
  TURBO_PERMISSION,
  type PermissionResident,
} from "@/features/sessions/permission-status";
import { cn } from "@/lib/cn";
import { useApi, useMachine } from "@/lib/machines/context";
import { mq } from "@/lib/machines/query";

type Source = components["schemas"]["Source"];
type ComposerChoice = components["schemas"]["ComposerChoice"];
type ComposerPrefs = components["schemas"]["ComposerPrefs"];
type TurboLive = components["schemas"]["TurboLive"];

/**
 * Persist permission mode picks with optimistic cache update, rollback + error
 * reporting on failure, and idle Turbo restart tracking.
 */
export function usePermissionSave({
  source,
  scope,
  liveTurbo,
  residentPhase,
}: {
  source: Source;
  scope?: string;
  liveTurbo?: TurboLive | null;
  residentPhase?: components["schemas"]["ResidentPhase"] | null;
}) {
  const api = useApi();
  const machine = useMachine();
  const queryClient = useQueryClient();
  const prefsKey = scope ? `${source}/${scope}` : null;
  const scopeKey = `${machine}|${source}|${scope ?? ""}`;

  const [permErrorState, setPermErrorState] = useState<{
    key: string;
    message: string;
    revertedTo: string | null;
  } | null>(null);
  const permissionSaveError = permErrorState?.key === scopeKey ? permErrorState.message : null;
  const permissionSaveRevertedTo = permErrorState?.key === scopeKey ? permErrorState.revertedTo : null;
  const clearPermissionSaveError = () => setPermErrorState(null);

  const [turboRestartState, setTurboRestartState] = useState<{ key: string; wantTurbo: boolean } | null>(null);
  const activeTurboRestart = turboRestartState?.key === scopeKey ? turboRestartState : null;
  useEffect(() => {
    if (!activeTurboRestart) return;
    if (!liveTurbo || liveTurbo.unavailable || liveTurbo.on === activeTurboRestart.wantTurbo) {
      setTurboRestartState(null);
    }
  }, [activeTurboRestart, liveTurbo]);

  const lastStampMsRef = useRef(0);

  const mutation = useMutation({
    networkMode: "always",
    mutationFn: async ({ permission }: { permission: string; previous?: string }) => {
      const patch: ComposerChoice = { permission };
      const res = scope
        ? await api.PUT("/api/composer-prefs/{source}/{id}", {
            params: { path: { source, id: scope } },
            body: patch,
          })
        : await api.PUT("/api/composer-prefs/{source}", {
            params: { path: { source } },
            body: patch,
          });
      const rawError = "error" in res ? (res as { error?: unknown }).error : undefined;
      if (rawError) throw new ApiError(rawError);
      if (!res.response.ok) throw new Error(`HTTP ${res.response.status}`);
      return res.data;
    },
    onMutate: ({ permission, previous }) => {
      setPermErrorState(null);
      const prevBulk = queryClient.getQueryData<ComposerPrefs>(mq(machine, "composer-prefs"));
      const prevSingle = scope
        ? queryClient.getQueryData<ComposerChoice>(mq(machine, "composer-prefs-session", source, scope))
        : undefined;
      const nowMs = Math.max(Date.now(), lastStampMsRef.current + 1);
      lastStampMsRef.current = nowMs;
      const stampedAt = new Date(nowMs).toISOString();
      const stamped: ComposerChoice = { permission, updatedAt: stampedAt };
      const forDefault: ComposerChoice = permission === TURBO_PERMISSION ? { updatedAt: stampedAt } : stamped;
      queryClient.setQueryData<ComposerPrefs>(mq(machine, "composer-prefs"), (old) => {
        const doc = old ?? { defaults: {}, sessions: {} };
        return {
          defaults: { ...doc.defaults, [source]: { ...doc.defaults[source], ...forDefault } },
          sessions: prefsKey
            ? { ...doc.sessions, [prefsKey]: { ...doc.sessions[prefsKey], ...stamped } }
            : doc.sessions,
        };
      });
      if (scope) {
        queryClient.setQueryData<ComposerChoice>(mq(machine, "composer-prefs-session", source, scope), (old) => ({
          ...old,
          ...stamped,
        }));
      }
      const revertedTo =
        previous ??
        prevSingle?.permission ??
        (prefsKey ? prevBulk?.sessions[prefsKey]?.permission : prevBulk?.defaults[source]?.permission) ??
        null;
      return { prevBulk, prevSingle, key: scopeKey, revertedTo, stampedAt };
    },
    onSuccess: (doc) => {
      if (doc) {
        queryClient.setQueryData(mq(machine, "composer-prefs"), doc);
        if (scope && prefsKey && doc.sessions[prefsKey]) {
          queryClient.setQueryData(mq(machine, "composer-prefs-session", source, scope), doc.sessions[prefsKey]);
        }
      }
    },
    onError: (error, vars, ctx) => {
      if (ctx) {
        const currentSingle = scope
          ? queryClient.getQueryData<ComposerChoice>(mq(machine, "composer-prefs-session", source, scope))
          : undefined;
        const currentBulk = queryClient.getQueryData<ComposerPrefs>(mq(machine, "composer-prefs"));
        const currentChoice = scope
          ? (currentSingle ?? (prefsKey ? currentBulk?.sessions[prefsKey] : undefined))
          : currentBulk?.defaults[source];
        const stillShowsFailedPick =
          currentChoice?.permission === vars.permission && currentChoice?.updatedAt === ctx.stampedAt;

        if (stillShowsFailedPick) {
          queryClient.setQueryData(mq(machine, "composer-prefs"), ctx.prevBulk);
          if (scope) {
            queryClient.setQueryData(mq(machine, "composer-prefs-session", source, scope), ctx.prevSingle);
          }
          setPermErrorState({ key: ctx.key, message: errorText(error), revertedTo: ctx.revertedTo });
          setTurboRestartState(null);
        } else {
          void queryClient.invalidateQueries({ queryKey: mq(machine, "composer-prefs") });
          if (scope) {
            void queryClient.invalidateQueries({ queryKey: mq(machine, "composer-prefs-session", source, scope) });
          }
        }
      } else {
        setTurboRestartState(null);
      }
    },
  });

  const save = (permission: string, previous?: string) => {
    if (scope && liveTurbo && residentPhase === "idle" && (permission === TURBO_PERMISSION) !== liveTurbo.on) {
      setTurboRestartState({ key: scopeKey, wantTurbo: permission === TURBO_PERMISSION });
    }
    mutation.mutate({ permission, previous });
  };

  return {
    save,
    permissionSaving: mutation.isPending,
    permissionSaveError,
    permissionSaveRevertedTo,
    clearPermissionSaveError,
    turboRestarting: activeTurboRestart !== null,
  };
}

type PermissionChoice = Pick<
  ReturnType<typeof useComposerChoice>,
  "permissionOptions" | "activePermission" | "setPermission"
> &
  Partial<
    Pick<
      ReturnType<typeof useComposerChoice>,
      "turboStillOn" | "turboPending" | "turboUnavailable" | "permissionSaving" | "turboRestarting"
    >
  >;

/**
 * Turbo's row: Droppen's own mode, not the agent's, so what it does is said in
 * Droppen's words, in this page's language. Its name is "Turbo" in every
 * language, as every other mode's name is the agent's own.
 */
function turboWords<O extends { value: string; label: string; hint?: string; about?: string }>(
  option: O,
  t: (key: string) => string,
): O {
  if (option.value !== TURBO_PERMISSION) return option;
  return {
    ...option,
    label: "Turbo",
    hint: t("restarts agent, skips all prompts"),
    about: t(
      "restarts this session's agent with its skip-all-permissions flag and its most permissive mode: every tool call, terminal commands included, goes ahead unasked. Switching it on or off restarts the agent, which stops its background tasks (dev servers, sub-agents)",
    ),
  };
}

function withHint(prefix: string, existing?: string): string {
  return existing ? `${prefix} · ${existing}` : prefix;
}

/** The permission-mode chip for the composer card bar (2C 30px rounded-sm trigger). */
export function ComposerPermissionChip({
  source,
  choice,
  resident,
  hasPendingApproval = false,
  turnRunning = false,
  iconOnlyNarrow = false,
}: {
  source: Source;
  choice: PermissionChoice;
  resident?: PermissionResident | null;
  hasPendingApproval?: boolean;
  turnRunning?: boolean;
  /** Below `25rem` (`400px`) tray width, render icon-only while preserving full name in aria-label and title. */
  iconOnlyNarrow?: boolean;
}) {
  const { t } = useTranslation();
  const dynamic = isDynamicCatalogSource(source);
  if (choice.permissionOptions.length === 0) return null;

  const status = permissionStatus({
    source,
    picked: choice.activePermission,
    resident,
    hasPendingApproval,
    turnRunning,
    turboRestarting: choice.turboRestarting === true,
    turboFallback: {
      stillOn: choice.turboStillOn === true,
      pending: choice.turboPending === true,
      unavailable: choice.turboUnavailable === true,
    },
  });

  const activeOption = choice.permissionOptions.find((o) => o.value === choice.activePermission);
  const permissionDanger =
    DANGER_PERMISSIONS.has(choice.activePermission) ||
    (activeOption !== undefined && "danger" in activeOption && activeOption.danger === true) ||
    status.turboStillOn;

  const baseOptions = dynamic
    ? choice.permissionOptions.map((option) => turboWords(option, t))
    : choice.permissionOptions.map((option) => withCliPermissionHint(source, option, t));

  const permissionOptions =
    (status.pending || status.unavailable) && status.effective !== null
      ? baseOptions.map((option) => {
          const existingHint = "hint" in option && typeof option.hint === "string" ? option.hint : undefined;
          if (option.value === status.effective) {
            return { ...option, hint: withHint(t("In effect"), existingHint) };
          }
          if (option.value === choice.activePermission) {
            return {
              ...option,
              hint: withHint(status.unavailable ? t("Unavailable") : t("Pending"), existingHint),
            };
          }
          return option;
        })
      : baseOptions;

  // Picking another Claude mode leaves commands already running alone, in
  // place or behind a restart that waits for them: said while there are some.
  const current = status.effective ?? choice.activePermission;
  const runningNote = source === "claude" && (resident?.background ?? 0) > 0 ? t("running commands finish") : null;
  const shownOptions = runningNote
    ? permissionOptions.map((option) => {
        if (option.value === current) return option;
        const existingHint = "hint" in option && typeof option.hint === "string" ? option.hint : undefined;
        return { ...option, hint: existingHint ? `${existingHint} · ${runningNote}` : runningNote };
      })
    : permissionOptions;

  const labels = new Map(baseOptions.map((o) => [o.value, o.label]));

  const note = status.turboUnavailable
    ? t("Turbo unavailable: the agent would not start with its skip-all flag")
    : (formatPermissionNotice(status, t, labels) ?? undefined);

  const indicator =
    choice.permissionSaving === true ? (
      <span
        aria-hidden="true"
        data-permission-saving-dot=""
        data-signal="warn"
        className="flex shrink-0 text-warn-fg"
      >
        <LiveDot />
      </span>
    ) : status.pending ? (
      <span
        aria-hidden="true"
        data-permission-pending-dot=""
        data-shape="dot"
        data-signal="warn"
        className="size-1.5 shrink-0 rounded-full bg-warn"
      />
    ) : undefined;

  const permissionLabel = t("permission");
  const activeLabel = labels.get(choice.activePermission) ?? choice.activePermission;
  const activeOptionShown = shownOptions.find((o) => o.value === choice.activePermission);
  const activeDetail =
    note ??
    (activeOptionShown && "about" in activeOptionShown && typeof activeOptionShown.about === "string"
      ? activeOptionShown.about
      : activeOptionShown && "hint" in activeOptionShown && typeof activeOptionShown.hint === "string"
        ? activeOptionShown.hint
        : undefined);
  const cliHints = !dynamic && shownOptions.some((o) => "hint" in o && typeof o.hint === "string" && o.hint.length > 0);
  const fullLabel = `${permissionLabel}: ${activeLabel}`;
  const fullTitle = activeDetail ? `${fullLabel} — ${activeDetail}` : fullLabel;

  return (
    <ComposerSelect
      ghost
      icon={permissionDanger ? ShieldWarningIcon : ShieldCheckIcon}
      indicator={indicator}
      label={permissionLabel}
      ariaLabel={iconOnlyNarrow ? fullLabel : undefined}
      title={iconOnlyNarrow ? fullTitle : undefined}
      value={choice.activePermission}
      options={shownOptions}
      onChange={choice.setPermission}
      danger={permissionDanger}
      className={cn(
        "h-7.5 max-w-36 gap-1.5 rounded-sm px-2.5 font-sans font-normal text-fg max-md:max-w-28 max-md:gap-1 max-md:px-1.5",
        iconOnlyNarrow && "@max-[25rem]/tray:min-w-7.5 @max-[25rem]/tray:justify-center @max-[25rem]/tray:gap-0.5 @max-[25rem]/tray:px-0",
      )}
      valueClassName={iconOnlyNarrow ? "@max-[25rem]/tray:sr-only" : undefined}
      iconClassName="max-md:hidden"
      // Built-in Claude Code and Codex permission menus wrap plain-language
      // hints onto their own line and raise the list cap so the last option
      // remains visible without clipping; ACP, Antigravity, and Turbo stay on
      // the standard 20rem single-line list.
      listClassName={cliHints ? "max-w-[min(var(--available-width),26rem)] max-h-[min(var(--available-height),28rem)]" : undefined}
      wrapHints={cliHints}
      note={note}
    />
  );
}
