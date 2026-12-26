import { WarningIcon, XIcon } from "@phosphor-icons/react";
import { useCallback, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import type { components } from "@/api/schema";
import { Notice } from "@/components/notice";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import { isSendableModelId, useAccountLastModel } from "./account-last-model";
export { isSendableModelId } from "./account-last-model";

type AccountKind = components["schemas"]["AccountKind"];
type ComposerPrefs = components["schemas"]["ComposerPrefs"];
type ModelInfo = components["schemas"]["ModelInfo"];
type ModelListSource = components["schemas"]["ModelListSource"];
type Source = components["schemas"]["Source"];
type StaticCliSource = "claude" | "codex";

/** What the composer holds while an agent's model list is unknown: nothing to send. */
const NO_MODEL: ModelInfo = { id: "", label: null, efforts: [], defaultEffort: null };

/**
 * The concrete, sendable model id a user sees on screen for `model`: its
 * resolved label when that label is itself a valid model id (e.g.
 * `claude-opus-5-6`), otherwise `model.id` (e.g. `GLM-5.3` or `opus` when the
 * label is descriptive like `opus → glm-5-max` or `fable (latest)`).
 */
export function displayedModelId(model: ModelInfo): string | null {
  if (model.label && isSendableModelId(model.label)) return model.label;
  return model.id && isSendableModelId(model.id) ? model.id : null;
}

/** The human-readable model name shown on the picker trigger. */
export function modelDisplayName(model: ModelInfo): string {
  return model.label ?? model.id;
}

/** Why switching accounts changed the active model shown to the user. */
export type ModelAccountChangeReason = "not_in_list" | "account_sets" | "last_run";

export interface ModelAccountChange {
  from: string;
  to: string;
  reason: ModelAccountChangeReason;
}

/** Settled model state captured once the account and its model list are ready. */
export interface ModelSnapshot {
  source: Source;
  /** Identifies the agent (`source`, or `acp:<acpAgent>` for ACP). */
  agentKey: string;
  /** Identifies the account (`accountId`, or `"__local__"`). */
  accountKey: string;
  /** Active `ModelInfo.id` (what the request sends). */
  modelId: string;
  /** Visible text shown on the picker trigger. */
  display: string;
  /** Raw `ModelInfo.label` (`null` when `id` is shown verbatim). */
  label: string | null;
  /** True only when the account's env block explicitly configured this entry. */
  setByAccount: boolean;
  /** True when the model came from this fallback account's own last-run session. */
  fromLastRun?: boolean;
}

/**
 * Whether `model` was explicitly configured by an `account_env` block: either
 * a tier override (`alias → target`) or the block's named `ANTHROPIC_MODEL` at
 * `catalog[0]` — never an unmapped fallback alias like `opus (latest)`.
 */
export function isModelSetByAccount(
  model: ModelInfo,
  catalog: readonly ModelInfo[],
  modelSource: ModelListSource | "pending",
): boolean {
  if (modelSource !== "account_env" || !model.id) return false;
  if (model.label?.includes(" → ")) return true;
  return catalog[0]?.id === model.id && !(model.label?.endsWith(" (latest)"));
}

/**
 * Pure classifier for a settled model transition: decides what (if any)
 * model-change notice should be displayed across initial mount, agent switch,
 * user pick (including auto-rotation), late catalog arrival, and account switch.
 */
export function classifyModelTransition({
  prev,
  next,
  userPicked,
  currentNotice,
}: {
  prev: ModelSnapshot | null;
  next: ModelSnapshot;
  userPicked: boolean;
  currentNotice: ModelAccountChange | null;
}): ModelAccountChange | null {
  if (!prev) return null;
  if (prev.source !== next.source || prev.agentKey !== next.agentKey) return null;
  if (userPicked) return null;
  if (prev.accountKey === next.accountKey) return currentNotice;
  // Account switched without a user pick.
  if (prev.display === next.display) {
    return currentNotice && currentNotice.from === next.display ? null : currentNotice;
  }
  // Same tier alias resolving from `(latest)` on fallback to its concrete name
  // on a live account is not a model change — both send the same alias — unless
  // the new account explicitly remapped that alias (e.g. `opus → glm-5-max`).
  if (prev.modelId === next.modelId && prev.label === `${prev.modelId} (latest)` && !next.setByAccount) {
    return null;
  }
  if (currentNotice && currentNotice.from === next.display) return null;
  const reason: ModelAccountChangeReason = next.setByAccount
    ? "account_sets"
    : next.fromLastRun
      ? "last_run"
      : "not_in_list";
  return { from: prev.display, to: next.display, reason };
}

type ResolveModelFn = (
  models: ModelInfo[],
  wanted: string | undefined,
  source: StaticCliSource,
  options?: { preserveExact?: boolean; carriedModel?: ModelInfo | null },
) => { options: ModelInfo[]; active: ModelInfo; custom: boolean };

/**
 * Keeps the visible model stable when switching onto an account whose model
 * list is unavailable (fallback), without writing anything to `composer-prefs`,
 * and records an explicit notice whenever an account switch genuinely changes
 * the active model (either because the new account's list omits the previous
 * model or because the new account's env block sets its own model).
 */
export function useAccountModelContinuity({
  source,
  agentKey,
  accountKey,
  accountId = null,
  accountKind = null,
  accountReady,
  catalog,
  modelSource,
  wanted,
  dynamic,
  cli,
  atDefault = false,
  rememberAccountModel = false,
  prefs,
  prefsPending = false,
  prefsFailed = false,
  resolve,
}: {
  source: Source;
  /** Identifies the agent (`source`, or `acp:<acpAgent>` for ACP). */
  agentKey: string;
  accountKey: string;
  /** Effective account UUID for this start surface, or `null` for local login. */
  accountId?: string | null;
  /** Account kind when known (`local` / `env` / `oauth_token`), to avoid flashing fallback before an env account's list answers. */
  accountKind?: AccountKind | null;
  accountReady: boolean;
  catalog: ModelInfo[];
  modelSource: ModelListSource | "pending";
  wanted: string | undefined;
  dynamic: boolean;
  cli: StaticCliSource;
  /** True for a schedule currently following "CLI default" / "agent default". */
  atDefault?: boolean;
  /** Remember the last model this Claude account ran when its model list is fallback and no explicit/carried/server model exists. */
  rememberAccountModel?: boolean;
  prefs?: ComposerPrefs;
  prefsPending?: boolean;
  prefsFailed?: boolean;
  resolve: ResolveModelFn;
}) {
  const modelsPending = modelSource === "pending";
  const modelsAreFallback = !dynamic && modelSource === "fallback";

  // In-memory only (never persisted to composer-prefs): what the last
  // authoritative account showed for this agent, so switching to a fallback
  // account preserves it and switching back restores the original account.
  const carryRef = useRef<{ agentKey: string; id: string; fromId: string; model: ModelInfo } | null>(null);
  const settledRef = useRef<ModelSnapshot | null>(null);
  const userPickedRef = useRef(false);
  const [noticeEntry, setNoticeEntry] = useState<{ agentKey: string; change: ModelAccountChange } | null>(null);
  const [, bumpCarry] = useState(0);
  const [rememberResetToken, setRememberResetToken] = useState(0);

  const carried = carryRef.current;
  const matchesCarriedSourcePick = !wanted || (carried !== null && wanted === carried.fromId);
  const useCarried =
    !dynamic &&
    !atDefault &&
    (modelsAreFallback || modelsPending) &&
    carried !== null &&
    carried.agentKey === agentKey &&
    matchesCarriedSourcePick;

  // Only active when all three hold: fallback list (or known `env` account
  // loading its list), no stored/server model, and no in-page carried model.
  const eligibleForRemembered =
    rememberAccountModel && source === "claude" && !dynamic && !atDefault && !useCarried && !wanted;
  const remembered = useAccountLastModel({
    eligible: eligibleForRemembered,
    scopeKey: `${agentKey}\0${accountKey}`,
    resetToken: rememberResetToken,
    accountReady,
    accountId,
    accountKind,
    modelsPending,
    modelsAreFallback,
    prefs,
    prefsPending,
    prefsFailed,
  });
  const modelLoading = eligibleForRemembered && remembered.pending;
  const useRemembered = eligibleForRemembered && !modelLoading && remembered.model !== null;

  const effectiveWanted = useCarried ? carried!.id : useRemembered ? remembered.model! : wanted;
  const preserveExact = !dynamic && (modelsAreFallback || modelsPending);

  const resolveEffective = useCallback(
    (target: string | undefined, carriedModel: ModelInfo | null) => {
      if (!catalog.length) return { options: [] as ModelInfo[], active: NO_MODEL, custom: false };
      const r = resolve(catalog, target, cli, { preserveExact, carriedModel });
      // An ACP/Antigravity agent takes only what it published: a stored pick it no
      // longer offers falls back to its first model rather than becoming a typed-in one.
      return dynamic && r.custom ? { options: catalog, active: catalog[0]!, custom: false } : r;
    },
    [catalog, cli, dynamic, preserveExact, resolve],
  );

  const { options: models, active: activeModel, custom: modelIsCustom } = modelLoading
    ? { options: catalog, active: NO_MODEL, custom: false }
    : resolveEffective(effectiveWanted, useCarried ? carried!.model : useRemembered ? remembered.template : null);

  const activeDisplay = activeModel.id ? modelDisplayName(activeModel) : "";
  const activeSendable = activeModel.id ? displayedModelId(activeModel) : null;
  const activeId = activeModel.id;
  const activeLabel = activeModel.label ?? null;
  const activeEfforts = activeModel.efforts ?? null;
  const activeDefaultEffort = activeModel.defaultEffort ?? null;
  const setByAccount = isModelSetByAccount(activeModel, catalog, modelSource);
  const fromLastRun = useRemembered && remembered.fromLastRun;

  useEffect(() => {
    if (!accountReady || modelsPending || modelLoading || atDefault || !activeId) return;
    const next: ModelSnapshot = {
      source,
      agentKey,
      accountKey,
      modelId: activeId,
      display: activeDisplay,
      label: activeLabel,
      setByAccount,
      fromLastRun,
    };
    const userPicked = userPickedRef.current;
    userPickedRef.current = false;
    const prev = settledRef.current;
    setNoticeEntry((cur) => {
      const currentNotice = cur?.agentKey === agentKey ? cur.change : null;
      const nextNotice = classifyModelTransition({ prev, next, userPicked, currentNotice });
      return nextNotice ? { agentKey, change: nextNotice } : null;
    });
    settledRef.current = next;
    if (!modelsAreFallback && activeSendable) {
      carryRef.current = {
        agentKey,
        id: activeSendable,
        fromId: activeId,
        model: {
          id: activeSendable,
          label: null,
          efforts: activeEfforts,
          defaultEffort: activeDefaultEffort,
        },
      };
    }
  }, [
    accountReady,
    modelsPending,
    modelLoading,
    modelsAreFallback,
    atDefault,
    source,
    agentKey,
    accountKey,
    setByAccount,
    fromLastRun,
    activeId,
    activeLabel,
    activeDisplay,
    activeSendable,
    activeEfforts,
    activeDefaultEffort,
  ]);

  const dismissModelChange = useCallback(() => setNoticeEntry(null), []);
  const resetRememberedModel = useCallback(() => setRememberResetToken((n) => n + 1), []);
  const markUserPick = useCallback(
    (nextId: string) => {
      // An explicit pick drops any carried fallback model so choosing the same
      // alias in the fallback list takes effect immediately. Only mark the
      // transition as user-initiated when the pick actually resolves to a
      // different active model than what is already shown — otherwise the
      // settling effect will not re-run and a stale flag would swallow the
      // next real account-switch notice.
      if (carryRef.current) {
        carryRef.current = null;
        bumpCarry((n) => n + 1);
      }
      setNoticeEntry(null);
      const nextActive = nextId ? resolveEffective(nextId, null).active : NO_MODEL;
      const nextDisplay = nextActive.id ? modelDisplayName(nextActive) : "";
      const sameActive =
        !atDefault &&
        nextActive.id === activeId &&
        nextDisplay === activeDisplay &&
        (nextActive.label ?? null) === activeLabel;
      if (nextActive.id && !sameActive) {
        userPickedRef.current = true;
      }
    },
    [atDefault, activeId, activeDisplay, activeLabel, resolveEffective],
  );

  return {
    models,
    activeModel,
    modelIsCustom,
    modelIsCarried: (useCarried || useRemembered) && modelIsCustom,
    modelFromFallbackMemory: useRemembered,
    modelLoading,
    modelsAreFallback,
    modelChange: noticeEntry?.agentKey === agentKey ? noticeEntry.change : null,
    dismissModelChange,
    resetRememberedModel,
    markUserPick,
  };
}

/**
 * A mark beside the model picker when the list it offers is the static guess,
 * or leaves out `hidden` of an ACP agent's models: ones whose ids look like a
 * credential, which the device does not show or send back.
 */
export function ModelSourceHint({ fallback, hidden = 0 }: { fallback: boolean; hidden?: number }) {
  const { t } = useTranslation();
  if (!fallback && hidden === 0) return null;
  if (hidden > 0) {
    const said = t("{{n}} of the agent's models are not shown: their ids look like credentials", { n: hidden });
    return (
      <span data-signal="warn" className="flex shrink-0 items-center text-warn-fg/70" title={said} aria-label={said}>
        <WarningIcon className="size-3 shrink-0" />
      </span>
    );
  }
  const short = t("Model list unavailable: check the model before you send");
  const detail = t(
    "This account does not publish a model list, so the options here are a fallback list. Confirm the model ID is supported by your account or gateway before sending, or choose custom to enter one.",
  );
  return (
    <Popover>
      <PopoverTrigger
        openOnHover
        delay={150}
        data-signal="warn"
        data-model-fallback-hint=""
        className="inline-flex max-w-full cursor-pointer items-center gap-1 px-1 py-0.5 text-left font-mono text-2xs leading-4 text-warn-fg hover:underline"
      >
        <WarningIcon className="size-3 shrink-0" />
        <span className="min-w-0 break-words">{short}</span>
      </PopoverTrigger>
      <PopoverContent side="top" className="w-72 max-w-[calc(100vw-2rem)]">
        <div className="flex flex-col gap-1 font-mono text-2xs leading-4">
          <span data-signal="warn" className="text-warn-fg">{short}</span>
          <span className="text-muted">{detail}</span>
        </div>
      </PopoverContent>
    </Popover>
  );
}

/**
 * Visible notice rendered near the composer whenever switching accounts
 * actually changed the active model (either because the new account's list
 * omits the previous model or because the new account sets its own model).
 * Keeps a persistent live region (`role="status"`) so screen readers announce
 * changes reliably when the notice appears.
 */
export function ModelChangeNotice({
  change,
  onDismiss,
}: {
  change: ModelAccountChange | null | undefined;
  onDismiss?: () => void;
}) {
  const { t } = useTranslation();
  const text = !change
    ? null
    : change.reason === "account_sets"
      ? t("Model changed from {{from}} to {{to}} — this account sets {{to}}.", { from: change.from, to: change.to })
      : change.reason === "last_run"
        ? t("Model changed from {{from}} to {{to}} — {{to}} is what this account last ran.", { from: change.from, to: change.to })
        : t("Model changed from {{from}} to {{to}} — {{from}} is not in this account's list.", { from: change.from, to: change.to });
  return (
    <div role="status" aria-live="polite">
      {change && text && (
        <Notice signal="warn">
          <div data-model-change={change.reason} className="flex items-start gap-1.5">
            <span className="min-w-0 flex-1 break-words">{text}</span>
            {onDismiss && (
              <button
                type="button"
                aria-label={t("dismiss")}
                onClick={onDismiss}
                data-signal="warn"
                className="flex size-4 shrink-0 cursor-pointer items-center justify-center hover:bg-warn/15"
              >
                <XIcon className="size-3" />
              </button>
            )}
          </div>
        </Notice>
      )}
    </div>
  );
}
