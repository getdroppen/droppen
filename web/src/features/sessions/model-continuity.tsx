import { WarningIcon, XIcon } from "@phosphor-icons/react";
import { useCallback, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import type { components } from "@/api/schema";
import { Notice } from "@/components/notice";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";

type ModelInfo = components["schemas"]["ModelInfo"];
type ModelListSource = components["schemas"]["ModelListSource"];
type Source = components["schemas"]["Source"];
type StaticCliSource = "claude" | "codex";

/** What the composer holds while an agent's model list is unknown: nothing to send. */
const NO_MODEL: ModelInfo = { id: "", label: null, efforts: [], defaultEffort: null };

/** `MODEL_PATTERN` in `drive/composer_prefs.rs`, and the same 100-char bound. */
const SENDABLE_MODEL = /^[A-Za-z0-9][\w.:-]*(?:\[[A-Za-z0-9]+\])?$/;

function isSendableModelId(id: string): boolean {
  return id.length <= 100 && SENDABLE_MODEL.test(id);
}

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
export type ModelAccountChangeReason = "not_in_list" | "account_sets";

export interface ModelAccountChange {
  from: string;
  to: string;
  reason: ModelAccountChangeReason;
}

/**
 * Who caused the settled model snapshot to move from `prev` to `next`:
 * - `"initial"`: first settled snapshot, nothing to compare against yet.
 * - `"agent_switch"`: CLI source or ACP agent changed (not an account switch).
 * - `"user_pick"`: the user explicitly picked a model (including when automatic
 *   rotation subsequently moves accounts to serve that picked model).
 * - `"late_catalog"`: same account, model list settled/refreshed later.
 * - `"account_switch"`: the account changed without a user model pick.
 */
export type ModelTransitionCause =
  | "initial"
  | "agent_switch"
  | "user_pick"
  | "late_catalog"
  | "account_switch";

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
  /** Where the catalog came from (`"cache"` | `"account_env"` | `"fallback"`). */
  modelSource: ModelListSource;
  /** True only when the account's env block explicitly configured this entry. */
  setByAccount: boolean;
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
 * Pure classifier for a settled model transition: decides who caused the
 * transition and what (if any) model-change notice should be displayed.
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
}): { cause: ModelTransitionCause; notice: ModelAccountChange | null } {
  if (!prev) return { cause: "initial", notice: null };
  if (prev.source !== next.source || prev.agentKey !== next.agentKey) {
    return { cause: "agent_switch", notice: null };
  }
  if (userPicked) {
    return { cause: "user_pick", notice: null };
  }
  if (prev.accountKey === next.accountKey) {
    return { cause: "late_catalog", notice: currentNotice };
  }
  // Account switched without a user pick.
  if (prev.display === next.display) {
    return {
      cause: "account_switch",
      notice: currentNotice && currentNotice.from === next.display ? null : currentNotice,
    };
  }
  // Same tier alias resolving from `(latest)` on fallback to its concrete name
  // on a live account is not a model change — both send the same alias — unless
  // the new account explicitly remapped that alias (e.g. `opus → glm-5-max`).
  if (prev.modelId === next.modelId && prev.label === `${prev.modelId} (latest)` && !next.setByAccount) {
    return { cause: "account_switch", notice: null };
  }
  if (currentNotice && currentNotice.from === next.display) {
    return { cause: "account_switch", notice: null };
  }
  const reason: ModelAccountChangeReason = next.setByAccount ? "account_sets" : "not_in_list";
  return {
    cause: "account_switch",
    notice: { from: prev.display, to: next.display, reason },
  };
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
  accountReady,
  catalog,
  modelSource,
  wanted,
  dynamic,
  cli,
  atDefault = false,
  resolve,
}: {
  source: Source;
  /** Identifies the agent (`source`, or `acp:<acpAgent>` for ACP). */
  agentKey: string;
  accountKey: string;
  accountReady: boolean;
  catalog: ModelInfo[];
  modelSource: ModelListSource | "pending";
  wanted: string | undefined;
  dynamic: boolean;
  cli: StaticCliSource;
  /** True for a schedule currently following "CLI default" / "agent default". */
  atDefault?: boolean;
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
  const [modelChange, setModelChange] = useState<ModelAccountChange | null>(null);
  const [, bumpCarry] = useState(0);

  if (carryRef.current && carryRef.current.agentKey !== agentKey) carryRef.current = null;
  if (settledRef.current && (settledRef.current.source !== source || settledRef.current.agentKey !== agentKey)) {
    settledRef.current = null;
    userPickedRef.current = false;
  }

  const carried = carryRef.current;
  const matchesCarriedSourcePick = !wanted || (carried !== null && wanted === carried.fromId);
  const useCarried =
    !dynamic &&
    !atDefault &&
    (modelsAreFallback || modelsPending) &&
    carried !== null &&
    carried.agentKey === agentKey &&
    matchesCarriedSourcePick;
  const effectiveWanted = useCarried ? carried!.id : wanted;
  const preserveExact = !dynamic && (modelsAreFallback || modelsPending);

  const resolved = catalog.length
    ? resolve(catalog, effectiveWanted, cli, {
        preserveExact,
        carriedModel: useCarried ? carried!.model : null,
      })
    : { options: [], active: NO_MODEL, custom: false };
  // An ACP/Antigravity agent takes only what it published: a stored pick it no
  // longer offers falls back to its first model rather than becoming a typed-in one.
  const { options: models, active: activeModel, custom: modelIsCustom } =
    dynamic && resolved.custom ? { options: catalog, active: catalog[0]!, custom: false } : resolved;

  const activeDisplay = activeModel.id ? modelDisplayName(activeModel) : "";
  const activeSendable = activeModel.id ? displayedModelId(activeModel) : null;
  const activeId = activeModel.id;
  const activeLabel = activeModel.label ?? null;
  const activeEfforts = activeModel.efforts ?? null;
  const activeDefaultEffort = activeModel.defaultEffort ?? null;
  const setByAccount = isModelSetByAccount(activeModel, catalog, modelSource);

  useEffect(() => {
    setModelChange(null);
  }, [source, agentKey]);

  useEffect(() => {
    if (!accountReady || modelsPending || atDefault || !activeId) return;
    const next: ModelSnapshot = {
      source,
      agentKey,
      accountKey,
      modelId: activeId,
      display: activeDisplay,
      label: activeLabel,
      modelSource,
      setByAccount,
    };
    const userPicked = userPickedRef.current;
    userPickedRef.current = false;
    const prev = settledRef.current;
    setModelChange((cur) => classifyModelTransition({ prev, next, userPicked, currentNotice: cur }).notice);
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
    modelsAreFallback,
    atDefault,
    source,
    agentKey,
    accountKey,
    modelSource,
    setByAccount,
    activeId,
    activeLabel,
    activeDisplay,
    activeSendable,
    activeEfforts,
    activeDefaultEffort,
  ]);

  const dismissModelChange = useCallback(() => setModelChange(null), []);
  const markUserPick = useCallback(() => {
    // An explicit pick drops any carried fallback model so choosing the same
    // alias in the fallback list takes effect immediately, and marks this
    // transition as user-initiated even if auto-rotation subsequently moves
    // the session onto another account for the chosen model.
    if (carryRef.current) {
      carryRef.current = null;
      bumpCarry((n) => n + 1);
    }
    userPickedRef.current = true;
    setModelChange(null);
  }, []);

  return {
    models,
    activeModel,
    modelIsCustom,
    modelIsCarried: useCarried && modelIsCustom,
    modelsAreFallback,
    modelChange,
    dismissModelChange,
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
