import { WarningIcon, XIcon } from "@phosphor-icons/react";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import type { components } from "@/api/schema";
import { Notice } from "@/components/notice";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";

type ModelInfo = components["schemas"]["ModelInfo"];
type ModelListSource = components["schemas"]["ModelListSource"];
type SessionRotation = components["schemas"]["SessionRotation"];
type Source = components["schemas"]["Source"];
type StaticCliSource = "claude" | "codex";
type TranscriptItem = components["schemas"]["TranscriptItem"];

/**
 * Model id representing "omit `--model` and let Claude Code choose from its
 * own environment/settings". Never sent over the wire.
 */
export const CLAUDE_OWN_DEFAULT_ID = "";

/**
 * Per-(machine, session) record of the last observed account and manual
 * account-switch transcript boundary, kept in module memory so leaving and
 * returning to a session preserves the boundary until a full page reload.
 */
const sessionAccountState = new Map<
  string,
  { lastAccountKey: string; boundary: { accountKey: string; afterIndex: number } | null }
>();

function sessionAccountStateKey(machine: string, sessionId: string): string {
  return `${machine}\0${sessionId}`;
}

/** Exact static fallback order returned by `crates/droppen-provider-claude-code/src/models.rs`. */
const STATIC_CLAUDE_FALLBACK_IDS = ["fable", "opus", "sonnet", "haiku"] as const;

/**
 * True only when `catalog` matches the full unpromoted static fallback list in
 * its exact default order (`fable`, `opus`, `sonnet`, `haiku` each labelled
 * `<id> (latest)`). A promoted alias (e.g. `[opus, fable, sonnet, haiku]`) or
 * promoted concrete model returns `false` so the user's last-used model stays first.
 */
export function isStaticFallbackCatalog(catalog: readonly ModelInfo[]): boolean {
  return (
    catalog.length === STATIC_CLAUDE_FALLBACK_IDS.length &&
    STATIC_CLAUDE_FALLBACK_IDS.every(
      (id, index) => catalog[index]!.id === id && catalog[index]!.label === `${id} (latest)`,
    )
  );
}

/** Synthetic option that omits `--model` so Claude Code uses its own default. */
export function claudeDefaultModelOption(label: string): ModelInfo {
  return {
    id: CLAUDE_OWN_DEFAULT_ID,
    label,
    efforts: ["low", "medium", "high", "xhigh", "max"],
    defaultEffort: "medium",
  };
}

/**
 * For Claude on a fallback list (new sessions and schedules), offer "Claude
 * Code's own default" (omits `--model`) as the default when nothing was
 * promoted or explicitly picked, instead of guessing `fable (latest)`.
 */
export function useClaudeFallbackCatalog(
  source: Source,
  modelSource: ModelListSource | "pending",
  rawCatalog: ModelInfo[],
  accountSlotKey: string,
  forceInclude = false,
) {
  const { t } = useTranslation();
  const ownDefaultOption = useMemo(
    () => claudeDefaultModelOption(t("Claude Code's own default")),
    [t],
  );
  const catalog = useMemo(() => {
    if (forceInclude) {
      return rawCatalog.some((m) => m.id === CLAUDE_OWN_DEFAULT_ID)
        ? rawCatalog
        : [ownDefaultOption, ...rawCatalog];
    }
    if (source !== "claude" || modelSource !== "fallback") return rawCatalog;
    return isStaticFallbackCatalog(rawCatalog)
      ? [ownDefaultOption, ...rawCatalog]
      : [...rawCatalog, ownDefaultOption];
  }, [forceInclude, source, modelSource, rawCatalog, ownDefaultOption]);
  const [ownDefaultForSlot, setOwnDefaultForSlot] = useState<string | null>(null);
  const ownDefaultSelected =
    (forceInclude || (source === "claude" && modelSource === "fallback")) &&
    ownDefaultForSlot === accountSlotKey;
  const selectOwnDefault = useCallback(() => setOwnDefaultForSlot(accountSlotKey), [accountSlotKey]);
  const clearOwnDefault = useCallback(() => setOwnDefaultForSlot(null), []);
  return { catalog, ownDefaultSelected, selectOwnDefault, clearOwnDefault };
}

/** Session transcript context used to decide statelessly whether the current account has a real reply for the active model. */
export interface SessionReplyContext {
  items: readonly Pick<TranscriptItem, "role" | "isError" | "synthetic" | "model" | "timestamp">[];
  startIndex: number;
  rotation?: SessionRotation | null;
  stateIn: boolean;
}

const CLAUDE_TIER_ALIASES = new Set(["fable", "mythos", "opus", "sonnet", "haiku"]);

function normalizeModelName(id: string): string {
  return id.trim().toLowerCase().replace(/\[1m\]$/, "");
}

/**
 * True only when the reply's full model name matches `activeModelId` (ignoring
 * case and a trailing `[1m]` window suffix), or when `activeModelId` is a
 * Claude tier alias (`opus`, `sonnet`, `haiku`, `fable`, `mythos`) whose tier
 * token appears in the reply model.
 */
export function replyMatchesActiveModel(activeModelId: string, replyModel: string): boolean {
  const want = normalizeModelName(activeModelId);
  const got = normalizeModelName(replyModel);
  if (!want || !got) return false;
  if (want === got) return true;
  if (CLAUDE_TIER_ALIASES.has(want)) {
    const parts = got.split(/[-.:/]/).filter(Boolean);
    return parts.includes(want);
  }
  return false;
}

/**
 * True when an existing session already has a genuine assistant reply (not
 * `synthetic`, not `isError`, carrying a real sendable `model`) under the
 * current account matching `activeModelId`.
 */
export function hasVerifiedReplyForModel(
  items: readonly Pick<TranscriptItem, "role" | "isError" | "synthetic" | "model" | "timestamp">[],
  activeModelId: string,
  options: {
    startIndex?: number;
    afterIndex?: number;
    afterTimestamp?: string | null;
  } = {},
): boolean {
  if (!activeModelId || !isSendableModelId(activeModelId)) return false;
  const startIndex = options.startIndex ?? 0;
  for (let i = 0; i < items.length; i++) {
    if (options.afterIndex !== undefined && startIndex + i < options.afterIndex) continue;
    const item = items[i]!;
    if (item.role !== "assistant" || item.isError || item.synthetic) continue;
    if (options.afterTimestamp && (!item.timestamp || item.timestamp <= options.afterTimestamp)) continue;
    const replyModel = item.model?.trim();
    if (!replyModel || !isSendableModelId(replyModel)) continue;
    if (replyMatchesActiveModel(activeModelId, replyModel)) return true;
  }
  return false;
}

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
  /** True when the user explicitly chose this snapshot's model (not auto-defaulted). */
  userPickedModel?: boolean;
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
  // Switching from or to an auto-defaulted "own default" (empty model id) is
  // not a model-change event: the user never pinned a concrete model.
  if ((!prev.modelId && !prev.userPickedModel) || (!next.modelId && !next.userPickedModel)) {
    return null;
  }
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
  const reason: ModelAccountChangeReason = next.setByAccount ? "account_sets" : "not_in_list";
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
  machine = "",
  source,
  agentKey,
  accountKey,
  accountReady,
  catalog: rawCatalog,
  modelSource,
  wanted,
  dynamic,
  cli,
  atDefault = false,
  includeClaudeDefault = false,
  userPickedOwnDefault = false,
  sessionScope,
  hasSessionModel = false,
  sessionOwnDefault = false,
  sessionReplies,
  resolve,
}: {
  /** Machine key so switching machines on a mounted view never compares across devices. */
  machine?: string;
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
  /** True for new sessions so Claude fallback catalogs offer "Claude Code's own default". */
  includeClaudeDefault?: boolean;
  /** True when the caller's own state records an explicit user pick of "Claude Code's own default" (e.g. schedule form). */
  userPickedOwnDefault?: boolean;
  /** Existing session id when inside a session composer. */
  sessionScope?: string;
  /** True once an existing session has a CLI-reported or stored session-level model. */
  hasSessionModel?: boolean;
  /** True when this session's cached start row explicitly recorded empty model (started with own default). */
  sessionOwnDefault?: boolean;
  /** Existing session transcript/account context for stateless fallback-hint suppression. */
  sessionReplies?: SessionReplyContext;
  resolve: ResolveModelFn;
}) {
  const awaitingOwnDefault =
    !!sessionScope &&
    source === "claude" &&
    !hasSessionModel &&
    (modelSource === "fallback" || (modelSource === "pending" && sessionOwnDefault));
  const slotKey = `${machine}:${agentKey}`;
  const offerOwnDefault = includeClaudeDefault || awaitingOwnDefault;
  const fallbackCatalog = useClaudeFallbackCatalog(
    offerOwnDefault ? source : "codex",
    modelSource,
    rawCatalog,
    slotKey,
    awaitingOwnDefault,
  );
  const catalog = offerOwnDefault ? fallbackCatalog.catalog : rawCatalog;
  const modelsPending = modelSource === "pending";
  const rawModelsAreFallback = !dynamic && modelSource === "fallback";

  // In-memory only (never persisted to composer-prefs): what the last
  // authoritative account showed for this agent, so switching to a fallback
  // account preserves it and switching back restores the original account.
  const carryRef = useRef<{ agentKey: string; id: string; fromId: string; model: ModelInfo } | null>(null);
  const settledRef = useRef<ModelSnapshot | null>(null);
  const userPickedRef = useRef(false);
  const prevMachineRef = useRef(machine);
  if (prevMachineRef.current !== machine) {
    prevMachineRef.current = machine;
    carryRef.current = null;
    settledRef.current = null;
    userPickedRef.current = false;
  }
  let manualSwitchBoundary: { accountKey: string; afterIndex: number } | null = null;
  if (sessionScope && sessionReplies?.stateIn) {
    const stateKey = sessionAccountStateKey(machine, sessionScope);
    const prevState = sessionAccountState.get(stateKey);
    if (!prevState) {
      sessionAccountState.set(stateKey, { lastAccountKey: accountKey, boundary: null });
    } else if (prevState.lastAccountKey !== accountKey) {
      const nextBoundary = {
        accountKey,
        afterIndex: sessionReplies.startIndex + sessionReplies.items.length,
      };
      sessionAccountState.set(stateKey, { lastAccountKey: accountKey, boundary: nextBoundary });
      manualSwitchBoundary = nextBoundary;
    } else {
      manualSwitchBoundary = prevState.boundary;
    }
  }
  const [noticeEntry, setNoticeEntry] = useState<{ machine: string; agentKey: string; change: ModelAccountChange } | null>(null);
  const [, bumpCarry] = useState(0);

  const carried = carryRef.current;
  const matchesCarriedSourcePick = wanted === undefined || (carried !== null && wanted === carried.fromId);
  const useCarried =
    !dynamic &&
    !atDefault &&
    !awaitingOwnDefault &&
    (rawModelsAreFallback || modelsPending) &&
    carried !== null &&
    carried.agentKey === agentKey &&
    matchesCarriedSourcePick;
  const effectiveWanted =
    awaitingOwnDefault || (includeClaudeDefault && fallbackCatalog.ownDefaultSelected)
      ? ""
      : useCarried
        ? carried!.id
        : wanted;
  const preserveExact = !dynamic && (rawModelsAreFallback || modelsPending);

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

  const { options: models, active: activeModel, custom: modelIsCustom } = resolveEffective(
    effectiveWanted,
    useCarried ? carried!.model : null,
  );

  const activeDisplay = activeModel.id || activeModel.label ? modelDisplayName(activeModel) : "";
  const activeSendable = activeModel.id ? displayedModelId(activeModel) : null;
  const activeId = activeModel.id;
  const activeLabel = activeModel.label ?? null;
  const activeEfforts = activeModel.efforts ?? null;
  const activeDefaultEffort = activeModel.defaultEffort ?? null;
  const setByAccount = isModelSetByAccount(activeModel, catalog, modelSource);
  const afterIndex =
    manualSwitchBoundary?.accountKey === accountKey
      ? manualSwitchBoundary.afterIndex
      : undefined;
  const afterTimestamp =
    sessionReplies?.rotation?.outcome === "switched" && sessionReplies.rotation.to?.id === accountKey
      ? sessionReplies.rotation.at
      : null;
  const replyVerified =
    !!sessionReplies?.stateIn &&
    hasVerifiedReplyForModel(sessionReplies.items, activeId, {
      startIndex: sessionReplies.startIndex,
      afterIndex,
      afterTimestamp,
    });
  const isClaudeOwnDefault = source === "claude" && activeId === "";
  const modelsAreFallback = rawModelsAreFallback && !isClaudeOwnDefault && !replyVerified;
  const ownDefaultPicked = userPickedOwnDefault || fallbackCatalog.ownDefaultSelected;

  useEffect(() => {
    if (!accountReady || modelsPending || atDefault || !activeDisplay) return;
    const next: ModelSnapshot = {
      source,
      agentKey,
      accountKey,
      modelId: activeId,
      display: activeDisplay,
      label: activeLabel,
      setByAccount,
      userPickedModel: activeId === "" ? ownDefaultPicked : undefined,
    };
    const userPicked = userPickedRef.current;
    userPickedRef.current = false;
    const prev = settledRef.current;
    setNoticeEntry((cur) => {
      const currentNotice = cur?.machine === machine && cur?.agentKey === agentKey ? cur.change : null;
      const nextNotice = classifyModelTransition({ prev, next, userPicked, currentNotice });
      return nextNotice ? { machine, agentKey, change: nextNotice } : null;
    });
    settledRef.current = next;
    if (!rawModelsAreFallback && activeSendable) {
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
    machine,
    accountReady,
    modelsPending,
    rawModelsAreFallback,
    atDefault,
    source,
    agentKey,
    accountKey,
    setByAccount,
    activeId,
    activeLabel,
    activeDisplay,
    activeSendable,
    activeEfforts,
    activeDefaultEffort,
    ownDefaultPicked,
  ]);

  const dismissModelChange = useCallback(() => setNoticeEntry(null), []);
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
      if (includeClaudeDefault) {
        if (nextId === "") fallbackCatalog.selectOwnDefault();
        else fallbackCatalog.clearOwnDefault();
      }
      setNoticeEntry(null);
      const nextActive = nextId
        ? resolveEffective(nextId, null).active
        : (catalog.find((m) => m.id === "") ?? NO_MODEL);
      const nextDisplay = nextActive.id || nextActive.label ? modelDisplayName(nextActive) : "";
      const sameActive =
        !atDefault &&
        nextActive.id === activeId &&
        nextDisplay === activeDisplay &&
        (nextActive.label ?? null) === activeLabel;
      if (nextDisplay && !sameActive) {
        userPickedRef.current = true;
      }
    },
    [atDefault, activeId, activeDisplay, activeLabel, catalog, includeClaudeDefault, fallbackCatalog.selectOwnDefault, fallbackCatalog.clearOwnDefault, resolveEffective],
  );

  return {
    models,
    activeModel,
    modelIsCustom,
    modelIsCarried: useCarried && modelIsCustom,
    modelsAreFallback,
    modelChange: noticeEntry?.machine === machine && noticeEntry?.agentKey === agentKey ? noticeEntry.change : null,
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
    const said =
      hidden === 1
        ? t("1 of the agent's models is not shown: its id looks like a credential")
        : t("{{n}} of the agent's models are not shown: their ids look like credentials", { n: hidden });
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
