/*
 * Resolves the starting model for a Claude account whose model list cannot be
 * read (`source: "fallback"`), without adding APIs or writing preferences:
 *
 * 1. The model this account last ran on this device (from active non-archived
 *    sessions + `composer-prefs` bulk snapshot / single-session GET supplement).
 * 2. When the account has never run, its lookup fails, or the lookup times out,
 *    the first model from the local login's list (`GET /api/models?source=claude`)
 *    when that list is real (not `fallback`), preserving its concrete id and
 *    effort ladder just like an in-page carry. Otherwise `null` (caller uses
 *    the first static fallback entry).
 *
 * All lookup stages share a single 3-second total budget from the start of
 * loading, while request failures settle immediately without waiting. Once
 * settled for a `(page, account)` pair, the result is pinned until the user
 * switches accounts, picks a model manually, or sends from this page.
 */
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { components } from "@/api/schema";
import { useGlobalFeedSelector, type GlobalFeedState } from "@/app/global-feed";
import { useApi, useMachine } from "@/lib/machines/context";
import { mq } from "@/lib/machines/query";

type AccountKind = components["schemas"]["AccountKind"];
type ComposerChoice = components["schemas"]["ComposerChoice"];
type ComposerPrefs = components["schemas"]["ComposerPrefs"];
type ModelInfo = components["schemas"]["ModelInfo"];
type ModelList = components["schemas"]["ModelList"];
type SessionSummary = components["schemas"]["SessionSummary"];

/** `MODEL_PATTERN` in `drive/composer_prefs.rs`, and the same 100-char bound. */
const SENDABLE_MODEL = /^[A-Za-z0-9][\w.:-]*(?:\[[A-Za-z0-9]+\])?$/;

/** Would the send routes accept `id` as a `--model`? Shared across composer & continuity modules. */
export function isSendableModelId(id: string | null | undefined): id is string {
  return typeof id === "string" && id.length > 0 && id.length <= 100 && SENDABLE_MODEL.test(id);
}

/** Concrete sendable model id for a listed entry (matches `displayedModelId`). */
function concreteModelId(model: ModelInfo): string | null {
  if (isSendableModelId(model.label)) return model.label;
  return isSendableModelId(model.id) ? model.id : null;
}

/** Extract the first concrete model + effort metadata from a non-fallback local model list. */
function firstLocalModel(data: ModelList | undefined): { model: string; template: ModelInfo } | null {
  if (!data || data.source === "fallback" || data.models.length === 0) return null;
  const first = data.models[0]!;
  const id = concreteModelId(first);
  if (!id) return null;
  return {
    model: id,
    template: {
      id,
      label: null,
      efforts: first.efforts ?? null,
      defaultEffort: first.defaultEffort ?? null,
    },
  };
}

/** Total time budget (ms) across all stages of fallback account model lookup. */
export const ACCOUNT_MODEL_LOOKUP_TIMEOUT_MS = 3_000;

/**
 * Maximum number of single-session `GET /api/composer-prefs/{source}/{id}`
 * lookups when recent sessions for an account are absent from the bulk cache.
 */
const MAX_SINGLE_PREFS_LOOKUPS = 5;

export type AccountSessionRow = Pick<SessionSummary, "id" | "source" | "accountId" | "updatedAt" | "createdAt"> & {
  archived?: boolean;
};

/**
 * Non-archived Claude sessions belonging to `accountId` on the current device,
 * newest `updatedAt` first. `accountId === null` matches only unbound local
 * login sessions and never mixes with gateway/managed accounts.
 */
export function accountSessionsFor(
  sessions: readonly AccountSessionRow[],
  accountId: string | null,
): AccountSessionRow[] {
  const target = accountId || null;
  const matches = sessions.filter(
    (s) => s.source === "claude" && s.archived !== true && (s.accountId || null) === target,
  );
  return matches.sort((a, b) =>
    b.updatedAt !== a.updatedAt
      ? b.updatedAt.localeCompare(a.updatedAt)
      : b.createdAt !== a.createdAt
        ? b.createdAt.localeCompare(a.createdAt)
        : b.id.localeCompare(a.id),
  );
}

export interface AccountLastModelResult {
  model: string | null;
  /** Optional model metadata (efforts/defaultEffort) when sourced from the local login's list. */
  template: ModelInfo | null;
  /** True when `model` came from this account's own last-run session (not local login's list). */
  fromLastRun: boolean;
  pending: boolean;
}

interface PinnedResult {
  pinKey: string;
  model: string | null;
  template: ModelInfo | null;
  fromLastRun: boolean;
}

export function useAccountLastModel({
  eligible,
  scopeKey,
  resetToken,
  accountReady,
  accountId,
  accountKind,
  modelsPending,
  modelsAreFallback,
  prefs,
  prefsPending,
  prefsFailed,
}: {
  eligible: boolean;
  scopeKey: string;
  resetToken: number;
  accountReady: boolean;
  accountId: string | null;
  accountKind: AccountKind | null;
  modelsPending: boolean;
  modelsAreFallback: boolean;
  prefs: ComposerPrefs | undefined;
  prefsPending: boolean;
  prefsFailed: boolean;
}): AccountLastModelResult {
  const api = useApi();
  const machine = useMachine();
  const queryClient = useQueryClient();

  const pinKey = `${scopeKey}\0${resetToken}`;
  const [pinned, setPinned] = useState<PinnedResult | null>(null);
  const [timedOutKey, setTimedOutKey] = useState<string | null>(null);
  const deadlineRef = useRef<{ pinKey: string; startedAt: number } | null>(null);

  const activePin = eligible && pinned?.pinKey === pinKey ? pinned : null;
  const timedOut = timedOutKey === pinKey;

  // Only show pre-fallback loading once the account is known to be an `env`
  // gateway (unknown / loading / failed `/api/accounts` or normal accounts stay
  // identical to main).
  const waitingEnvModels =
    eligible && activePin === null && accountReady && accountKind === "env" && modelsPending;
  const lookupActive =
    eligible && activePin === null && accountReady && modelsAreFallback;

  // Keep cached `composer-prefs` even if a background refetch fails.
  const prefsEffectiveFailed = prefs === undefined && prefsFailed;
  const prefsEffectivePending = prefs === undefined && prefsPending;

  // Subscribe only while actively resolving so hidden or existing sessions
  // never re-render on global session-list deltas.
  const feedSessions = useGlobalFeedSelector(
    useCallback(
      (state: GlobalFeedState) => (lookupActive && state.machine === machine ? state.sessions : null),
      [lookupActive, machine],
    ),
  );

  const sessionsQuery = useQuery({
    queryKey: mq(machine, "account-last-model-sessions", "claude"),
    queryFn: async () => {
      const res = await api.GET("/api/sessions", {
        params: { query: { source: "claude", scope: "all" } },
      });
      if (!res.data) throw new Error("cannot load sessions");
      return res.data.sessions;
    },
    enabled: lookupActive && !timedOut && !prefsEffectiveFailed && feedSessions === null,
    staleTime: 30_000,
    retry: false,
  });

  const sessions = feedSessions ?? sessionsQuery.data ?? null;
  const sessionsPending =
    lookupActive && !timedOut && !prefsEffectiveFailed && feedSessions === null && sessionsQuery.isPending;

  const candidates = useMemo(
    () => (lookupActive && sessions ? accountSessionsFor(sessions, accountId) : []),
    [lookupActive, sessions, accountId],
  );

  const newestBulkModel = useMemo(() => {
    if (!lookupActive || !prefs || candidates.length === 0) return null;
    const newest = candidates[0]!;
    const model = prefs.sessions[`claude/${newest.id}`]?.model;
    return isSendableModelId(model) ? model : null;
  }, [lookupActive, prefs, candidates]);

  const needsSingleLookup =
    lookupActive &&
    !timedOut &&
    !prefsEffectivePending &&
    !prefsEffectiveFailed &&
    prefs !== undefined &&
    !sessionsPending &&
    candidates.length > 0 &&
    newestBulkModel === null;

  const candidateKey = useMemo(
    () => candidates.slice(0, MAX_SINGLE_PREFS_LOOKUPS).map((c) => c.id).join(","),
    [candidates],
  );

  const singleQuery = useQuery({
    queryKey: mq(machine, "account-last-model", "claude", accountId ?? "__local__", candidateKey),
    queryFn: async (): Promise<string | null> => {
      let fetches = 0;
      for (const candidate of candidates) {
        const bulkModel = prefs?.sessions[`claude/${candidate.id}`]?.model;
        if (isSendableModelId(bulkModel)) return bulkModel;

        const cached = queryClient.getQueryData<ComposerChoice>(
          mq(machine, "composer-prefs-session", "claude", candidate.id),
        );
        if (cached !== undefined) {
          if (isSendableModelId(cached.model)) return cached.model;
          continue;
        }

        if (fetches >= MAX_SINGLE_PREFS_LOOKUPS) continue;
        fetches += 1;
        try {
          const res = await api.GET("/api/composer-prefs/{source}/{id}", {
            params: { path: { source: "claude", id: candidate.id } },
          });
          if (!res.data) return null;
          queryClient.setQueryData<ComposerChoice>(
            mq(machine, "composer-prefs-session", "claude", candidate.id),
            res.data,
          );
          if (isSendableModelId(res.data.model)) return res.data.model;
        } catch {
          return null;
        }
      }
      return null;
    },
    enabled: needsSingleLookup,
    staleTime: 60_000,
    retry: false,
  });

  const step1Pending =
    lookupActive &&
    !timedOut &&
    !prefsEffectiveFailed &&
    (prefsEffectivePending || sessionsPending || (needsSingleLookup && singleQuery.isPending));
  const step1Model =
    !lookupActive || prefsEffectiveFailed || step1Pending
      ? null
      : (newestBulkModel ?? (needsSingleLookup ? (singleQuery.data ?? null) : null));

  // Step 2: when step 1 finds no model (never ran, lookup failed, or timed out
  // with remaining budget), use the local login's first non-fallback model.
  const needsLocalList = lookupActive && !timedOut && !step1Pending && step1Model === null && accountId !== null;
  const localModelsQuery = useQuery({
    queryKey: mq(machine, "models", "claude", null),
    queryFn: async () => {
      const res = await api.GET("/api/models", { params: { query: { source: "claude" } } });
      if (!res.data) throw new Error("cannot load local models");
      return res.data;
    },
    enabled: needsLocalList,
    staleTime: 5 * 60_000,
    retry: false,
  });

  const step2Pending = needsLocalList && localModelsQuery.isPending;
  const rawPending = waitingEnvModels || step1Pending || step2Pending;
  const pending = rawPending && !timedOut;

  // Single 3-second total budget covering all stages for this `(page, account)`.
  useEffect(() => {
    if (!eligible || activePin !== null) {
      if (deadlineRef.current?.pinKey === pinKey) deadlineRef.current = null;
      return;
    }
    if (!rawPending || timedOut) return;
    const now = Date.now();
    if (!deadlineRef.current || deadlineRef.current.pinKey !== pinKey) {
      deadlineRef.current = { pinKey, startedAt: now };
    }
    const remaining = Math.max(0, ACCOUNT_MODEL_LOOKUP_TIMEOUT_MS - (now - deadlineRef.current.startedAt));
    const timer = setTimeout(() => {
      setTimedOutKey(pinKey);
    }, remaining);
    return () => clearTimeout(timer);
  }, [eligible, activePin, pinKey, rawPending, timedOut]);

  // Clear stale pin/timeout state when eligibility drops or account/send resets.
  useEffect(() => {
    if (pinned !== null && (!eligible || pinned.pinKey !== pinKey)) {
      setPinned(null);
    }
    if (timedOutKey !== null && (!eligible || timedOutKey !== pinKey)) {
      setTimedOutKey(null);
    }
    if (deadlineRef.current !== null && (!eligible || deadlineRef.current.pinKey !== pinKey)) {
      deadlineRef.current = null;
    }
  }, [eligible, pinKey, pinned, timedOutKey]);

  const localCandidate = useMemo(() => {
    if (!lookupActive && !(waitingEnvModels && timedOut)) return null;
    if (accountId === null) return null;
    const data =
      localModelsQuery.data ?? queryClient.getQueryData<ModelList>(mq(machine, "models", "claude", null));
    return firstLocalModel(data);
  }, [lookupActive, waitingEnvModels, timedOut, accountId, localModelsQuery.data, queryClient, machine]);

  const resolved: Omit<PinnedResult, "pinKey"> | null = useMemo(() => {
    if (activePin !== null) {
      return { model: activePin.model, template: activePin.template, fromLastRun: activePin.fromLastRun };
    }
    if (!eligible || pending) return null;
    if (!lookupActive && !(waitingEnvModels && timedOut)) return null;
    if (step1Model !== null) {
      return { model: step1Model, template: null, fromLastRun: true };
    }
    if (localCandidate !== null) {
      return { model: localCandidate.model, template: localCandidate.template, fromLastRun: false };
    }
    return { model: null, template: null, fromLastRun: false };
  }, [activePin, eligible, pending, lookupActive, waitingEnvModels, timedOut, step1Model, localCandidate]);

  // Pin the settled answer so session deltas or background refetches never
  // silently swap the model while the user is composing.
  useEffect(() => {
    if (activePin !== null || resolved === null) return;
    setPinned({ pinKey, ...resolved });
  }, [activePin, resolved, pinKey]);

  if (activePin !== null) {
    return {
      model: activePin.model,
      template: activePin.template,
      fromLastRun: activePin.fromLastRun,
      pending: false,
    };
  }
  if (!eligible) return { model: null, template: null, fromLastRun: false, pending: false };
  if (pending) return { model: null, template: null, fromLastRun: false, pending: true };
  if (resolved !== null) return { ...resolved, pending: false };
  return { model: null, template: null, fromLastRun: false, pending: false };
}
