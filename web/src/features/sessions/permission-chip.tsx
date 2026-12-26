/*
 * The permission-mode chip for the composer card bar (30px rounded-sm trigger).
 *
 * Moved out of `composer-controls.tsx` and wired to `permissionStatus()` so
 * the closed trigger shows a pending amber dot (or live saving dot while
 * persisting) and the open dropdown marks the running mode ("In effect") and
 * the picked mode ("Pending") via the select's existing `hint` slot.
 */
import { useMutation, useMutationState, useQueryClient } from "@tanstack/react-query";
import { ShieldCheckIcon, ShieldWarningIcon } from "@phosphor-icons/react";
import { useEffect, useState } from "react";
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
type TurboLive = components["schemas"]["TurboLive"];

/** A permission pick; `of` is the session, or the new-session screen, it was made for. */
interface PermissionPick {
  /** Greater than that of any pick made before it, wherever on the page. */
  n: number;
  of: string;
  permission: string;
  sessionOnly: boolean;
}

let picksMade = 0;

/** The page's picks, in the order they were made: every one on its way, and the ones made of late. */
const PICKS = { mutationKey: ["save-permission"] } as const;

/** How long a pick that failed waits to hear from the device which mode it has. */
const REREAD_MS = 3_000;

/**
 * Saves permission picks. One session's go to the device one at a time, in
 * order, and are kept out of the prefs cache until the device has them: a pick
 * that fails leaves the device's own value showing. Also tracks the restart an
 * idle agent makes when Turbo is switched.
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
  const { t } = useTranslation();
  const api = useApi();
  const machine = useMachine();
  const queryClient = useQueryClient();
  const scopeKey = `${machine}|${source}|${scope ?? ""}`;

  const [turboRestartState, setTurboRestartState] = useState<{ key: string; wantTurbo: boolean } | null>(null);
  const activeTurboRestart = turboRestartState?.key === scopeKey ? turboRestartState : null;
  useEffect(() => {
    if (!activeTurboRestart) return;
    if (!liveTurbo || liveTurbo.unavailable || liveTurbo.on === activeTurboRestart.wantTurbo) {
      setTurboRestartState(null);
    }
  }, [activeTurboRestart, liveTurbo]);

  const pickOf = ({ state }: { state: { variables: unknown; status: string } }) => ({
    ...(state.variables as PermissionPick),
    onTheWay: state.status === "pending",
  });
  const lastOf = (picks: ReturnType<typeof pickOf>[]) => picks.filter((pick) => pick.of === scopeKey).at(-1);
  // One at a time and in order: while any is on its way, the last one is.
  const newest = lastOf(useMutationState({ filters: PICKS, select: pickOf }));
  const picked = newest?.onTheWay ? newest.permission : null;
  /** The last pick as of now, which may be later than this render. */
  const lastPick = () => lastOf(queryClient.getMutationCache().findAll(PICKS).map(pickOf));

  const reread = async () => {
    let timer: ReturnType<typeof setTimeout> | undefined;
    await Promise.race([
      Promise.all([
        queryClient.invalidateQueries({ queryKey: mq(machine, "composer-prefs") }),
        queryClient.invalidateQueries({ queryKey: mq(machine, "composer-prefs-session", source, scope ?? "") }),
      ]),
      new Promise((resolve) => (timer = setTimeout(resolve, REREAD_MS))),
    ]);
    clearTimeout(timer);
  };

  const mutation = useMutation({
    mutationKey: [...PICKS.mutationKey, scopeKey],
    scope: { id: `save-permission|${scopeKey}` },
    networkMode: "always",
    mutationFn: async ({ permission, sessionOnly }: PermissionPick) => {
      const patch: ComposerChoice = { permission };
      const ofSession = { params: { path: { source, id: scope ?? "" } }, body: patch };
      const res = !scope
        ? await api.PUT("/api/composer-prefs/{source}", { params: { path: { source } }, body: patch })
        : sessionOnly
          ? await api.PUT("/api/composer-prefs/{source}/{id}/session-only", ofSession)
          : await api.PUT("/api/composer-prefs/{source}/{id}", ofSession);
      const rawError = "error" in res ? (res as { error?: unknown }).error : undefined;
      // A device from before this path does not have it, and over the account's
      // relay offers none it does not know. Its other path would set what a new
      // session starts with too, so it is not tried.
      if (sessionOnly && (res.response.status === 404 || new ApiError(rawError).code === "not_offered")) {
        throw new Error(t("Droppen on this device is too old for this setting; update it first"));
      }
      if (rawError) throw new ApiError(rawError);
      if (!res.response.ok) throw new Error(`HTTP ${res.response.status}`);
      return res.data;
    },
    onSuccess: async (doc) => {
      if (!doc) return reread();
      queryClient.setQueryData(mq(machine, "composer-prefs"), doc);
      const own = scope && doc.sessions[`${source}/${scope}`];
      if (own) queryClient.setQueryData(mq(machine, "composer-prefs-session", source, scope), own);
    },
    onError: async (_error, pick) => {
      if (lastPick()?.n !== pick.n) return;
      setTurboRestartState(null);
      await reread();
    },
  });

  /** `sessionOnly`: a pick for this session, which the next new one does not start with. */
  const save = (permission: string, sessionOnly = false) => {
    const last = lastPick();
    if (last?.onTheWay && last.permission === permission && last.sessionOnly === sessionOnly) return;
    if (scope && liveTurbo && residentPhase === "idle" && (permission === TURBO_PERMISSION) !== liveTurbo.on) {
      setTurboRestartState({ key: scopeKey, wantTurbo: permission === TURBO_PERMISSION });
    }
    mutation.mutate({ n: ++picksMade, of: scopeKey, permission, sessionOnly });
  };

  // A pick made here is void once a later one is made for the session in
  // another place. It is dropped, so that its failure is not told after all
  // when the page has forgotten the later one.
  const { reset } = mutation;
  const outdated = mutation.variables !== undefined && newest !== undefined && newest.n > mutation.variables.n;
  useEffect(() => {
    if (outdated) reset();
  }, [outdated, reset]);

  /** What became of the last pick, where the mode shown is `active`. */
  const outcome = (active: string) => {
    // The answer of a pick that was made can be lost: then `active` is that pick.
    const failed =
      mutation.isError && !outdated && mutation.variables.of === scopeKey && mutation.variables.permission !== active;
    return {
      permissionSaving: picked !== null,
      permissionSaveError: failed ? errorText(mutation.error) : null,
      permissionSaveRevertedTo: failed ? active : null,
      clearPermissionSaveError: reset,
    };
  };

  return { save, picked, outcome, turboRestarting: activeTurboRestart !== null };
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
