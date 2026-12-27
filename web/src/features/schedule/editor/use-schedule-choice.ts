/*
 * The model, effort and permission a scheduled task starts its sessions with,
 * in the shape the composer's own chips take (`useComposerChoice`).
 *
 * A pick stays in the form. The composer's hook writes every pick back as what
 * the next new session opens with, and a nightly task on another model is no
 * wish about that; this one only reads what it left there.
 */
import { useMemo } from "react";
import { useQuery } from "@tanstack/react-query";
import { useTranslation } from "react-i18next";
import type { components } from "@/api/schema";
import { isDynamicCatalogSource } from "@/features/accounts/providers";
import { useStartAccount } from "@/features/accounts/use-accounts";
import {
  commitCustomModel,
  DANGER_PERMISSIONS,
  defaultEffortOf,
  effortsOf,
  MODEL_FALLBACK,
  PERMISSION_OPTIONS,
  resolveModel,
  startingModel,
  useAccountModelContinuity,
  useComposerDefaultModel,
  type useComposerChoice,
} from "@/features/sessions/composer-controls";
import { claudeDefaultModelOption, isStaticFallbackCatalog } from "@/features/sessions/model-continuity";
import type { SessionSource } from "@/features/sessions/new-session-flow";
import { useApi, useMachine } from "@/lib/machines/context";
import { mq } from "@/lib/machines/query";
import { classifyPermission } from "../approval-model";
import type { ChoicePicks } from "./editor-model";

type ModelInfo = components["schemas"]["ModelInfo"];
type ComposerChoice = ReturnType<typeof useComposerChoice>;

/** What the task being edited has, while the form still names the agent it was opened with. */
export interface KeptChoice {
  model: string | null;
  effort: string | null;
  permission: string | null;
}

/** The mode every agent has for running without a person beside it, and the one a started session gets when none is named. */
const SAFE_MODE = "auto";

/**
 * Where a run that names no account lands today, asked for the model the task
 * would name; a new task with none to go by lets the device choose both, as a
 * new session does.
 */
export function useScheduleStart(source: SessionSource, picks: ChoicePicks, kept: KeptChoice | null) {
  const cli = source === "acp" ? "claude" : source;
  const last = useComposerDefaultModel(cli);
  const model = commitCustomModel(picks.model ?? (kept ? kept.model : last) ?? "");
  return useStartAccount(cli, model, model === null && kept === null, source !== "acp");
}

export function useScheduleChoice({
  source,
  acpAgent,
  accountId,
  accountReady = true,
  startModel,
  picks,
  onPick,
  kept,
  legacy = false,
}: {
  source: SessionSource;
  acpAgent: string | null;
  /** Whose models are offered. */
  accountId: string | null;
  /** False while initial account resolution is still loading. */
  accountReady?: boolean;
  /** The model the device pairs with the login a new task starts on. */
  startModel: string | null;
  picks: ChoicePicks;
  onPick: (picks: ChoicePicks) => void;
  kept: KeptChoice | null;
  /** True for a task made through the older routes, where nothing set means the CLI's own default. */
  legacy?: boolean;
}): { choice: ComposerChoice; model: string | null; effort: string | null; permission: string | null; dangerous: boolean } {
  const { t } = useTranslation();
  const api = useApi();
  const machine = useMachine();
  const acp = source === "acp";
  const dynamic = isDynamicCatalogSource(source);
  const cli = isDynamicCatalogSource(source) ? "codex" : source;

  // The composer's own caches: the same questions, asked the same way.
  const { data: prefs, isPending: prefsPending } = useQuery({
    queryKey: mq(machine, "composer-prefs"),
    queryFn: async () => (await api.GET("/api/composer-prefs")).data,
    staleTime: 5 * 60_000,
  });
  const modelAccount = source === "claude" || source === "agy" ? accountId : null;
  const { data: modelData, isError: modelsFailed } = useQuery({
    queryKey: mq(machine, "models", source, acp ? acpAgent : modelAccount),
    queryFn: async () =>
      (
        await api.GET("/api/models", {
          params: {
            query: {
              source,
              ...(modelAccount ? { accountId: modelAccount } : {}),
              ...(acp && acpAgent ? { acpAgent } : {}),
            },
          },
        })
      ).data,
    staleTime: 5 * 60_000,
    enabled: !acp || acpAgent !== null,
  });
  const rawCatalog = modelData?.models.length ? modelData.models : dynamic ? [] : MODEL_FALLBACK[cli];
  const modelSource: components["schemas"]["ModelListSource"] | "pending" = modelData
    ? modelData.source
    : modelsFailed
      ? "fallback"
      : "pending";
  const emptyModelLabel = acp
    ? t("agent default")
    : legacy
      ? source === "claude"
        ? t("Claude Code's own default")
        : t("CLI default")
      : t("New Session default");
  const ownDefaultOption = useMemo(
    () => claudeDefaultModelOption(emptyModelLabel),
    [emptyModelLabel],
  );
  const catalog = useMemo(() => {
    if (source !== "claude") return rawCatalog;
    if (modelSource === "fallback") {
      return isStaticFallbackCatalog(rawCatalog)
        ? [ownDefaultOption, ...rawCatalog]
        : [...rawCatalog, ownDefaultOption];
    }
    if (modelSource === "pending" && picks.model === "") {
      return [ownDefaultOption, ...rawCatalog];
    }
    return rawCatalog;
  }, [source, modelSource, rawCatalog, ownDefaultOption, picks.model]);
  const last = prefs?.defaults[source];

  // 「Follow the default」 is offered only where a task already does, or on a
  // Claude fallback list. New and non-legacy tasks follow the New Session
  // default; legacy tasks follow the CLI's own default.
  const unset: ModelInfo = {
    id: "",
    label: emptyModelLabel,
    efforts: null,
    defaultEffort: null,
  };
  const followsModel = kept !== null && kept.model === null;
  const hasOwnDefault = followsModel || catalog.some((m) => m.id === "");
  // Once the switched-to account's model list has arrived, if it does not offer
  // "own default", treat an empty pick as unset so display and saved `model`
  // stay identical. While the list is still loading, `catalog` keeps the option.
  const effectivePickedModel = picks.model === "" && !hasOwnDefault ? undefined : picks.model;
  const wantedModel =
    effectivePickedModel ?? (kept ? (kept.model ?? "") : dynamic ? last?.model : startingModel(last?.model, startModel));
  const atDefault = followsModel && !wantedModel;
  const continuity = useAccountModelContinuity({
    machine,
    source,
    agentKey: acp ? `acp:${acpAgent ?? ""}` : source,
    accountKey: acp ? "" : (modelAccount ?? "__local__"),
    accountReady: accountReady && !prefsPending,
    catalog,
    modelSource,
    wanted: effectivePickedModel !== undefined ? effectivePickedModel : (wantedModel || undefined),
    dynamic: dynamic && !kept?.model,
    cli,
    atDefault,
    userPickedOwnDefault: picks.model === "",
    resolve: resolveModel,
  });
  const active: ModelInfo = atDefault
    ? unset
    : continuity.activeModel.id || continuity.activeModel.label
      ? continuity.activeModel
      : { ...unset, id: wantedModel ?? "", label: null };
  const custom = !atDefault && continuity.modelIsCustom && !continuity.modelIsCarried;
  const offered = continuity.models.length > 0 ? continuity.models : catalog;
  const models = followsModel ? [unset, ...offered.filter((m) => m.id !== "")] : offered;

  const ownEffort = t("default");
  const followsEffort = kept !== null && kept.effort === null;
  const rungs = effortsOf(active.id ? active : undefined, source);
  const wantedEffort = picks.effort ?? (kept ? (kept.effort ?? "") : last?.effort);
  const effort =
    followsEffort && !wantedEffort ? null : wantedEffort && rungs.includes(wantedEffort) ? wantedEffort : defaultEffortOf(active, rungs);

  const listed = dynamic
    ? (modelData?.permissions ?? []).map((mode) => ({
        value: mode.id,
        label: mode.label || mode.id,
        ...(mode.description ? { hint: mode.description, about: mode.description } : {}),
        ...(mode.dangerous ? { danger: true } : {}),
      }))
    : // A run has nobody to ask: Claude's asking mode is refused for one.
      PERMISSION_OPTIONS[cli]
        .filter((mode) => classifyPermission(source, mode, false) !== "unknown")
        .map((mode) => ({ value: mode, label: mode }));
  // An ACP agent's modes are its own: left unset, it runs in the one it
  // starts in, and needs nobody's word on what a named one allows.
  const startsIn = acp ? "" : (listed.find((o) => o.value === SAFE_MODE)?.value ?? modelData?.defaultPermission ?? listed[0]?.value ?? "");
  const permission = picks.permission ?? (kept ? (kept.permission ?? "") : startsIn);
  const offersUnset = acp || (kept !== null && kept.permission === null);
  const unsetWords = acp ? t("agent default") : legacy ? t("CLI default") : t("safe default");
  const permissionOptions = [
    ...(offersUnset ? [{ value: "", label: unsetWords }] : []),
    ...listed,
    // A mode the list does not have (it is still on its way, or has moved on) is what the task runs with all the same.
    ...(permission && !listed.some((o) => o.value === permission) ? [{ value: permission, label: permission }] : []),
  ];
  const dangerous =
    DANGER_PERMISSIONS.has(permission) ||
    classifyPermission(source, permission, false) === "dangerous" ||
    listed.some((o) => o.value === permission && "danger" in o && o.danger === true);

  const effortOptions = rungs.length > 0 && followsEffort ? [ownEffort, ...rungs] : rungs;
  const pickModel = (id: string) => {
    continuity.markUserPick(id);
    const next = models.find((m) => m.id === id);
    const nextRungs = effortsOf(id ? next : undefined, source);
    const keeps = effort === null ? followsEffort : nextRungs.includes(effort);
    const converged = keeps ? null : defaultEffortOf(next, nextRungs);
    onPick({ ...picks, model: id, ...(converged ? { effort: converged } : {}) });
  };

  const followsSavedNewSessionModel =
    !legacy && source === "claude" && active.id === "" && Boolean(last?.model?.trim());
  const modelsAreFallback =
    continuity.modelsAreFallback || (modelSource === "fallback" && followsSavedNewSessionModel);

  return {
    choice: {
      models,
      activeModel: active,
      customModel: custom ? active.id : null,
      effortOptions,
      activeEffort: effort ?? (effortOptions.includes(ownEffort) ? ownEffort : null),
      modelsAreFallback,
      modelsHidden: dynamic ? (modelData?.hidden ?? 0) : 0,
      modelChange: continuity.modelChange,
      dismissModelChange: continuity.dismissModelChange,
      pickModel,
      setEffort: (next) => onPick({ ...picks, effort: next === ownEffort ? "" : next }),
      permissionOptions,
      activePermission: permission,
      setPermission: (next) => onPick({ ...picks, permission: next }),
      setSessionPermission: (next) => onPick({ ...picks, permission: next }),
      // Nothing is saved until the form is, and no process runs that a pick could restart.
      permissionLoading: false,
      permissionSaving: false,
      permissionSaveError: null,
      permissionSaveRevertedTo: null,
      clearPermissionSaveError: () => {},
      turboStillOn: false,
      turboPending: false,
      turboUnavailable: false,
      turboRestarting: false,
    },
    // What was not touched is saved as it was, even where the chips had to
    // show a nearby name for it.
    model: effectivePickedModel !== undefined ? effectivePickedModel || null : kept ? kept.model : active.id || null,
    effort: picks.model === undefined && picks.effort === undefined && kept ? kept.effort : effort,
    permission: permission || null,
    dangerous,
  };
}
